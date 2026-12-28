use lc_asr_core::{AsrError, Result, Window, WindowSegmenter};

use lc_asr_dsp::mean_f32;

use crate::RATE;

const FRAME: usize = 1600;
const ROLL: f64 = 0.2;

pub struct EnergySegmenter {
    threshold: f64,
    silence: f64,
    max_seconds: f64,
    update_seconds: f64,
    segment_id: u64,
    start: Option<f64>,
    last_voice: f64,
    last_update: f64,
    confirmed_end: f64,
}

impl Default for EnergySegmenter {
    fn default() -> Self {
        Self::new(0.003, 0.6, 8.0, 1.0).expect("valid energy defaults")
    }
}

impl EnergySegmenter {
    pub fn new(
        threshold: f64,
        silence: f64,
        max_seconds: f64,
        update_seconds: f64,
    ) -> Result<Self> {
        if [threshold, silence, max_seconds, update_seconds]
            .into_iter()
            .any(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(AsrError::new("invalid_options", "分段参数必须是有限正数。"));
        }
        Ok(Self {
            threshold,
            silence,
            max_seconds,
            update_seconds,
            segment_id: 0,
            start: None,
            last_voice: 0.0,
            last_update: 0.0,
            confirmed_end: 0.0,
        })
    }

    fn finish(&mut self, start: f64, end: f64, boundary: &str) -> Window {
        let window = Window {
            segment_id: self.segment_id,
            start,
            end,
            final_: true,
            boundary: boundary.into(),
        };
        self.segment_id += 1;
        self.confirmed_end = end;
        self.start = None;
        window
    }
}

impl WindowSegmenter for EnergySegmenter {
    fn start(&self) -> Option<f64> {
        self.start
    }

    fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>> {
        let mut finals = Vec::new();
        for (index, frame) in samples.chunks(FRAME).enumerate() {
            let begin = offset + (index * FRAME) as f64 / RATE;
            let end = begin + frame.len() as f64 / RATE;
            if f64::from(rms(frame)) >= self.threshold {
                if self.start.is_none() {
                    let start = self.confirmed_end.max(begin - ROLL);
                    self.start = Some(start);
                    self.last_update = start;
                }
                self.last_voice = end;
            }
            if let Some(start) = self.start {
                if end - start >= self.max_seconds {
                    finals.push(self.finish(start, end, "max_duration"));
                } else if end - self.last_voice >= self.silence {
                    finals.push(self.finish(start, end.min(self.last_voice + ROLL), "pause"));
                }
            }
        }
        Ok(finals)
    }

    fn partial(&mut self, end: f64) -> Option<Window> {
        let start = self.start?;
        if end - self.last_update < self.update_seconds {
            return None;
        }
        self.last_update = end;
        Some(Window::new(self.segment_id, start, end, false))
    }

    fn flush(&mut self, end: f64) -> Option<Window> {
        let start = self.start?;
        (end > start).then(|| self.finish(start, end, "end"))
    }
}

fn rms(frame: &[f32]) -> f32 {
    let mut squares = [0.0; FRAME];
    let squares = &mut squares[..frame.len()];
    for (square, &sample) in squares.iter_mut().zip(frame) {
        *square = sample * sample;
    }
    mean_f32(squares).sqrt()
}

#[cfg(test)]
mod tests {
    use super::rms;

    #[test]
    fn rms_matches_numpy_for_every_frame_length() {
        let frames = [
            (0..1600)
                .map(|i| ((i * 73) % 251 - 125) as f32 / 32768.0)
                .collect::<Vec<_>>(),
            (0..1600)
                .map(|i| ((i * 1193) % 8191 - 4095) as f32 / 16384.0 / (1 << (i % 21)) as f32)
                .collect(),
            vec![0.003; 1600],
        ];
        let reference = include_str!("../tests/fixtures/energy_rms_bits.txt");
        assert_eq!(reference.lines().count(), 1601);
        for (index, row) in reference.lines().skip(1).enumerate() {
            let length = index + 1;
            for (frame, (samples, expected)) in
                frames.iter().zip(row.split_whitespace()).enumerate()
            {
                let expected = u32::from_str_radix(expected, 16).unwrap();
                assert_eq!(
                    rms(&samples[..length]).to_bits(),
                    expected,
                    "frame {frame} length {length}"
                );
            }
        }
    }
}
