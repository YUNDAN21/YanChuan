//! Whisper-compatible 16 kHz, 80-bin log-Mel features for endpoint detectors.

use lc_asr_core::{Result, SAMPLE_RATE, validated_pcm};
use lc_asr_dsp::{RealFft, hanning, mean_f32, var_f32};

const FRAME_LENGTH: usize = 400;
const FRAME_SHIFT: usize = 160;
const PAD: usize = FRAME_LENGTH / 2;
const BINS: usize = FRAME_LENGTH / 2 + 1;
const MEL_BINS: usize = 80;

pub struct WhisperEndpointFeatures {
    context_samples: usize,
    window: Vec<f64>,
    mel: Vec<[f64; BINS]>,
    fft: RealFft,
}

impl WhisperEndpointFeatures {
    /// The context must contain at least one 160-sample hop.
    pub fn new(context_samples: usize) -> Self {
        assert!(context_samples >= FRAME_SHIFT);
        let mut window = hanning(FRAME_LENGTH + 1);
        window.pop();
        Self {
            context_samples,
            window,
            mel: mel_filters(),
            fft: RealFft::new(FRAME_LENGTH),
        }
    }

    pub fn context_samples(&self) -> usize {
        self.context_samples
    }

    pub fn shape(&self) -> [usize; 3] {
        [1, MEL_BINS, self.context_samples / FRAME_SHIFT]
    }

    /// Return a contiguous batch-by-Mel-by-frame tensor in row-major order.
    pub fn extract(&self, pcm: &[f32]) -> Result<Vec<f32>> {
        let pcm = validated_pcm(pcm, false)?;
        let pcm = &pcm[pcm.len().saturating_sub(self.context_samples)..];
        let mut normalized = vec![0.0; self.context_samples - pcm.len()];
        normalized.extend_from_slice(pcm);
        let mean = mean_f32(&normalized);
        let scale = (var_f32(&normalized) + 1e-7_f32).sqrt();
        let normalized: Vec<f64> = normalized
            .into_iter()
            .map(|value| f64::from((value - mean) / scale))
            .collect();

        let padded: Vec<_> = (0..self.context_samples + 2 * PAD)
            .map(|index| {
                let period = 2 * (self.context_samples - 1);
                let reflected = (index + period - PAD) % period;
                normalized[reflected.min(period - reflected)]
            })
            .collect();

        let frames = self.shape()[2];
        let mut fft = self.fft.buffer();
        let mut output = vec![0.0_f32; MEL_BINS * frames];
        for (index, frame) in padded
            .windows(FRAME_LENGTH)
            .step_by(FRAME_SHIFT)
            .enumerate()
        {
            let spectrum = fft.forward(frame.iter().zip(&self.window).map(|(x, w)| x * w));
            let power: [f64; BINS] = std::array::from_fn(|bin| {
                let value = spectrum[bin];
                let magnitude = f64::from(value.re as f32).hypot(f64::from(value.im as f32));
                magnitude * magnitude
            });
            for (mel, weights) in self.mel.iter().enumerate() {
                let energy = weights
                    .iter()
                    .zip(&power)
                    .fold(0.0, |sum, (weight, power)| sum + weight * power);
                let log = if energy < 1e-10 { 1e-10 } else { energy }.log10() as f32;
                if index < frames {
                    output[mel * frames + index] = log;
                }
            }
        }

        let peak = output.iter().copied().reduce(maximum_f32).unwrap();
        let floor = peak - 8.0;
        for value in &mut output {
            *value = (maximum_f32(*value, floor) + 4.0) / 4.0;
        }
        Ok(output)
    }
}

fn maximum_f32(left: f32, right: f32) -> f32 {
    if left >= right || left.is_nan() {
        left
    } else {
        right
    }
}

fn mel_filters() -> Vec<[f64; BINS]> {
    let log_step = 6.4_f64.ln() / 27.0;
    let nyquist = f64::from(SAMPLE_RATE) / 2.0;
    let max_mel = 15.0 + (nyquist / 1000.0).ln() / log_step;
    let mel_step = max_mel / (MEL_BINS + 1) as f64;
    let frequencies: [f64; MEL_BINS + 2] = std::array::from_fn(|index| {
        let mel = if index == MEL_BINS + 1 {
            max_mel
        } else {
            index as f64 * mel_step
        };
        if mel >= 15.0 {
            1000.0 * ((mel - 15.0) * log_step).exp()
        } else {
            mel * (200.0 / 3.0)
        }
    });

    (0..MEL_BINS)
        .map(|mel| {
            let left = frequencies[mel];
            let center = frequencies[mel + 1];
            let right = frequencies[mel + 2];
            let scale = 2.0 / (right - left);
            std::array::from_fn(|bin| {
                let frequency = bin as f64 * (nyquist / (BINS - 1) as f64);
                let lower = (frequency - left) / (center - left);
                let upper = (right - frequency) / (right - center);
                lower.min(upper).max(0.0) * scale
            })
        })
        .collect()
}
