//! Short-term acoustic grouping for one recording. No identity or voice store.
//! All input is 16 kHz mono and segmentation precedes assignment.
use std::f64::consts::TAU;

use lc_asr_dsp::RealFft;

const FFT: usize = 512;
const STEP: usize = 320;
const BANDS: usize = 36;
const MIN_ACTIVE: usize = 28;
const MAX_GROUPS: usize = 32;

/// Detect short pauses only when they are distinct from normal speech.
/// Keep a rolling minimum over two four-second blocks and a decaying peak.
/// Only used for opt-in speaker turn detection on 16 kHz mono input.
#[derive(Default)]
pub struct TurnPause {
    previous: Option<f32>,
    minimum: Option<f32>,
    recent_peak: f32,
    samples: usize,
    silence: usize,
    stationary: usize,
}

impl TurnPause {
    /// Provide consecutive frames, normally 8–10 ms long. A true value
    /// means the current frame is quiet. Check gap() before ending a turn.
    pub fn observe(&mut self, frame: &[f32]) -> bool {
        if frame.is_empty() {
            return false;
        }
        let power = frame.iter().map(|v| v * v).sum::<f32>() / frame.len() as f32;
        if self.samples >= 4 * 16_000 {
            self.previous = self.minimum.take();
            self.samples = 0;
        }
        self.samples += frame.len();
        let minimum = self.minimum.get_or_insert(power);
        *minimum = minimum.min(power);
        let floor = self.previous.map_or(*minimum, |old| old.min(*minimum));
        self.recent_peak = power.max(self.recent_peak * (1. - frame.len() as f32 / 32_000.));
        let silent = power < 1e-10;
        // A faint phoneme can be quiet too. Require a large drop from
        // recent speech, power near the ambient level, and low correlation.
        let stationary =
            floor >= 1e-7 && power <= floor * 1.75 && power <= self.recent_peak * 0.018 && {
                let correlation = frame.windows(2).map(|pair| pair[0] * pair[1]).sum::<f32>();
                correlation.abs() < 0.3 * power * frame.len() as f32
            };
        self.silence = if silent {
            self.silence.saturating_add(frame.len())
        } else {
            0
        };
        self.stationary = if stationary {
            self.stationary.saturating_add(frame.len())
        } else {
            0
        };
        silent || stationary
    }

    /// Return the observed duration in samples. Require more evidence for
    /// noisy pauses to avoid splitting on a weak syllable.
    pub fn gap(&self) -> Option<usize> {
        if self.silence >= 2048 {
            Some(self.silence)
        } else if self.stationary >= 2880 {
            Some(self.stationary)
        } else {
            None
        }
    }
}

/// Opaque, in-memory evidence for a single turn awaiting its time range.
pub struct SpeakerFeatures {
    mean: [f64; BANDS],
    spread: [f64; BANDS],
    log_pitch: f64,
}

impl SpeakerFeatures {
    fn distance(&self, other: &Self) -> f64 {
        let mut sum = 0.;
        for i in 0..BANDS {
            sum += (self.mean[i] - other.mean[i]).powi(2)
                + 0.5 * (self.spread[i] - other.spread[i]).powi(2);
        }
        let pitch = (self.log_pitch - other.log_pitch).abs().min(0.7);
        (sum / BANDS as f64 + (2.9 * pitch).powi(2)).sqrt()
    }

    fn update(&mut self, other: &Self, weight: f64) {
        for i in 0..BANDS {
            self.mean[i] += weight * (other.mean[i] - self.mean[i]);
            self.spread[i] += weight * (other.spread[i] - self.spread[i]);
        }
        self.log_pitch += weight * (other.log_pitch - self.log_pitch);
    }
}

struct Group {
    channel: u32,
    features: SpeakerFeatures,
    count: u32,
}

/// The numbering is stable for the lifetime of this object. A caller can
/// reconstruct it on file resume by replaying the same windows, in order.
pub struct SpeakerTracker {
    plan: RealFft,
    window: [f64; FFT],
    filters: [(usize, f64); FFT / 2 + 1],
    groups: Vec<Group>,
}

impl Default for SpeakerTracker {
    fn default() -> Self {
        let mel = |hz: f64| (1.0 + hz / 700.).ln();
        let window = std::array::from_fn(|i| 0.5 - 0.5 * (TAU * i as f64 / FFT as f64).cos());
        let filters = std::array::from_fn(|i| {
            let hz = i as f64 * 16_000. / FFT as f64;
            let position = ((mel(hz) - mel(70.0)) / (mel(7800.0) - mel(70.0)) * (BANDS + 1) as f64)
                .clamp(0., (BANDS + 1) as f64);
            (position.floor() as usize, position.fract())
        });
        Self {
            plan: RealFft::new(FFT),
            window,
            filters,
            groups: Vec::new(),
        }
    }
}

impl SpeakerTracker {
    /// Returns a one-based group number or None for insufficient or ambiguous
    /// speech. Do not train a group with a low-confidence match.
    pub fn observe(&mut self, samples: &[f32]) -> Option<u32> {
        let features = self.extract(samples)?;
        self.assign(features, 0)
    }

    /// Restrict matching and updates to the same input channel, while keeping
    /// group numbers unique across all channels for this session.
    pub fn assign(&mut self, features: SpeakerFeatures, channel: u32) -> Option<u32> {
        let mut best = (usize::MAX, f64::INFINITY);
        let mut next = f64::INFINITY;
        for (i, group) in self.groups.iter().enumerate() {
            if channel != group.channel {
                continue;
            }
            let distance = group.features.distance(&features);
            if distance < best.1 {
                next = best.1;
                best = (i, distance);
            } else {
                next = next.min(distance);
            }
        }
        if best.1 > 1.25 {
            if self.groups.len() == MAX_GROUPS {
                return None;
            }
            self.groups.push(Group {
                channel,
                features,
                count: 1,
            });
            return Some(self.groups.len() as u32);
        }
        if best.1 > 1.15 || best.1 > next * 0.94 {
            return None;
        }
        let group = &mut self.groups[best.0];
        if best.1 > 1.05 || best.1 > next * 0.90 {
            return Some(best.0 as u32 + 1);
        }
        group.count = (group.count + 1).min(12);
        group
            .features
            .update(&features, 1.0 / f64::from(group.count));
        Some(best.0 as u32 + 1)
    }

    /// Analyze before the final sentence event, without training any group.
    pub fn extract(&self, samples: &[f32]) -> Option<SpeakerFeatures> {
        if samples.len() < STEP * MIN_ACTIVE || !samples.iter().all(|v| v.is_finite()) {
            return None;
        }
        let energy = |frame: &[f32]| frame.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>();
        // Ignore isolated low samples and estimate the background from
        // the quietest twelfth of frames. A continuous voiced sound with
        // little level variation cannot provide a reliable noise estimate.
        let mut powers: Vec<_> = samples.windows(FFT).step_by(STEP).map(energy).collect();
        let peak = powers.iter().copied().fold(0., f64::max);
        let low = powers.len() / 12;
        let floor = *powers.select_nth_unstable_by(low, f64::total_cmp).1;
        let noise = if floor < peak * 0.25 { floor } else { 0. };
        let threshold = (peak * 0.0025).max(FFT as f64 * 1e-7).max(noise * 1.55);
        let mut buffer = self.plan.buffer();
        let mut mean = [0.0; BANDS];
        let mut spread = [0.0; BANDS];
        let mut pitches = Vec::new();
        let mut active = 0;
        let mut voiced = 0;
        for frame in samples.windows(FFT).step_by(STEP) {
            if energy(frame) < threshold {
                continue;
            }
            active += 1;
            if let Some(pitch) = pitch(frame) {
                pitches.push(pitch);
            } else {
                continue;
            }
            let spectrum = buffer.forward(
                frame
                    .iter()
                    .zip(self.window.iter())
                    .map(|(&s, &w)| f64::from(s) * w),
            );
            let mut bands = [0.; BANDS + 3];
            for (bin, &(i, weight)) in spectrum.iter().zip(&self.filters) {
                let power = bin.norm_sqr();
                bands[i] += power * (1.0 - weight);
                bands[i + 1] += power * weight;
            }
            let values = &mut bands[1..=BANDS];
            let floor = values.iter().sum::<f64>() * 1e-7 + 1e-16;
            for x in values.iter_mut() {
                *x = (*x + floor).ln();
            }
            // Remove the frame's overall gain before aggregating spectral shape.
            let center = values.iter().sum::<f64>() / BANDS as f64;
            voiced += 1;
            for i in 0..BANDS {
                let v = values[i] - center;
                let diff = v - mean[i];
                mean[i] += diff / voiced as f64;
                spread[i] += diff * (v - mean[i]);
            }
        }
        if active < MIN_ACTIVE || pitches.len() < 12 || pitches.len() * 6 < active {
            return None;
        }
        for value in &mut spread {
            *value = (*value / voiced as f64).max(0.).sqrt();
        }
        // A pure, sustained tone is not evidence of a speaker.
        if spread.iter().sum::<f64>() < 0.35 * BANDS as f64 {
            return None;
        }
        // Background energy flattens log spectra. Restore some contrast
        // without amplifying quiet bins or changing the audio sent to ASR.
        if noise > peak * 1e-5 {
            let gain = 1. + (noise / peak * 500.).sqrt().min(1.) * 0.38;
            for value in &mut mean {
                *value *= gain;
            }
        }
        pitches.sort_unstable_by(f64::total_cmp);
        Some(SpeakerFeatures {
            mean,
            spread,
            log_pitch: pitches[pitches.len() / 2].ln(),
        })
    }
}

// Normalized autocorrelation at 8 kHz. Prefer the first strong local maximum
// to avoid selecting a multiple of the fundamental period.
fn pitch(frame: &[f32]) -> Option<f64> {
    let mut x = [0.0; FFT / 2];
    let mut sum = 0.0;
    for (y, pair) in x.iter_mut().zip(frame.chunks_exact(2)) {
        *y = f64::from(pair[0]) + f64::from(pair[1]);
        sum += *y;
    }
    for v in &mut x {
        *v -= sum / (FFT / 2) as f64;
    }
    let mut correlations = [0.; 118];
    for lag in 19..correlations.len() {
        let (mut cross, mut power) = (0.0, 0.0);
        for i in lag..x.len() {
            let (a, b) = (x[i], x[i - lag]);
            cross += a * b;
            power += a * a + b * b;
        }
        correlations[lag] = 2.0 * cross / (power + 1e-12);
    }
    let peak = correlations.iter().copied().fold(0., f64::max);
    (20..117)
        .find(|&lag| {
            let r = correlations[lag];
            r >= 0.55 && r >= peak * 0.9 && r > correlations[lag - 1] && r >= correlations[lag + 1]
        })
        .map(|lag| 8000.0 / lag as f64)
}

/// Detect sustained changes in pitch and spectrum when speech overlaps and
/// the pause detector sees no gap. Both sides must have periodic speech.
/// The returned offset is relative to the start of the 1.92 s window.
pub const CHANGE_WINDOW: usize = 30_720;
pub const CHANGE_HOP: usize = 2_048;
pub const LONG_TURN: usize = 64_000;

/// Delay a possible cut until ordinary pauses have had a chance to close
/// the turn. Scan the look-back region only once per long turn.
pub fn first_change(samples: &[f32]) -> Option<usize> {
    let frames: Vec<_> = samples.chunks_exact(FFT).map(describe_frame).collect();
    change_in(&frames)
}

#[derive(Clone, Copy)]
enum Frame {
    Quiet,
    Other,
    Voiced(f64, f64),
}

fn describe_frame(frame: &[f32]) -> Frame {
    let energy: f32 = frame.iter().map(|x| x * x).sum();
    if energy < 1e-5 {
        return Frame::Quiet;
    }
    if let Some(p) = pitch(frame) {
        let high: f32 = frame.windows(2).map(|x| (x[1] - x[0]).powi(2)).sum();
        Frame::Voiced(p.ln(), f64::from((high / energy + 1e-5).ln()))
    } else {
        Frame::Other
    }
}

/// Cache each descriptor exactly once when overlapping live windows advance.
/// Arbitrary detector frame sizes are handled by the PCM fallback.
#[derive(Default)]
pub(crate) struct ChangeHistory(std::collections::VecDeque<Frame>);
impl ChangeHistory {
    pub(crate) fn push(&mut self, pcm: &[f32]) {
        if pcm.len() != FFT {
            return;
        }
        if self.0.len() == LONG_TURN / FFT {
            self.0.pop_front();
        }
        self.0.push_back(describe_frame(pcm));
    }
    #[cfg(test)]
    fn scan(&mut self,samples:&[f32])->Option<usize>{
        self.scan_cached(samples.len(),||first_change(samples))
    }
    pub(crate) fn scan_cached(&mut self,len:usize,fallback:impl FnOnce()->Option<usize>) -> Option<usize> {
        let n = len / FFT;
        if self.0.len() < n {
            return fallback();
        }
        let start = self.0.len() - n;
        change_in(&self.0.make_contiguous()[start..])
    }
}

fn change_in(frames: &[Frame]) -> Option<usize> {
    frames
        .windows(CHANGE_WINDOW / FFT)
        .step_by(CHANGE_HOP / FFT)
        .enumerate()
        .find_map(|(i, w)| change_point(w).map(|middle| i * CHANGE_HOP + middle))
}

fn change_point(samples: &[Frame]) -> Option<usize> {
    let mut sides = [(0f64, 0f64); 2];
    for (side, frames) in samples.chunks_exact(CHANGE_WINDOW / 2 / FFT).enumerate() {
        let mut pitches = Vec::new();
        let mut color = 0.;
        let mut silent = 0;
        for &frame in frames {
            if matches!(frame, Frame::Quiet) {
                silent += 1;
                if silent >= 4 {
                    return None;
                }
                continue;
            }
            silent = 0;
            if let Frame::Voiced(p, c) = frame {
                color += c;
                pitches.push(p);
            }
        }
        if pitches.len() < 10 {
            return None;
        }
        pitches.sort_unstable_by(f64::total_cmp);
        let n = pitches.len();
        if pitches[3 * n / 4] - pitches[n / 4] > 0.265 {
            return None;
        }
        sides[side] = (pitches[n / 2], color / n as f64);
    }
    let step = (sides[0].0 - sides[1].0).abs();
    let shift = (sides[0].1 - sides[1].1).abs();
    (step > 0.34 && step < 0.88 && (shift > 0.22 || step > 0.49)).then_some(CHANGE_WINDOW / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vowel(base: f64, shape: f64) -> Vec<f32> {
        (0..32000)
            .map(|i| {
                let t = i as f64 / 16000.;
                let phase = TAU * base * t + 1.4 * (t * TAU * 4.).sin();
                let v = (1..24)
                    .map(|h| {
                        let center = shape + 2. * (t * TAU * 2.).sin();
                        let gain = 0.1 / (h as f64) + (-((h as f64 - center) * 0.65).powi(2)).exp();
                        gain * (phase * h as f64).sin()
                    })
                    .sum::<f64>();
                (v * 0.2) as f32
            })
            .collect()
    }

    #[test]
    fn same_voice_on_different_inputs_never_shares_a_group() {
        let mut tracker = SpeakerTracker::default();
        let pcm = vowel(145., 5.);
        for (channel, expected) in [(1, 1), (2, 2), (1, 1), (2, 2)] {
            let f = tracker.extract(&pcm).unwrap();
            assert_eq!(tracker.assign(f, channel), Some(expected));
        }
    }

    #[test]
    fn cached_change_detector_matches_pcm_lookback() {
        let pcm: Vec<_> = (0..LONG_TURN)
            .map(|i| {
                let hz = if i < LONG_TURN / 2 { 130. } else { 240. };
                (TAU * hz * i as f64 / 16000.).sin() as f32
            })
            .collect();
        let mut history = ChangeHistory::default();
        for part in pcm.chunks_exact(FFT) {
            history.push(part);
        }
        let expected = first_change(&pcm);
        assert!(expected.is_some());
        assert_eq!(history.scan(&pcm), expected);
        assert_eq!(
            history.scan(&pcm[LONG_TURN - CHANGE_WINDOW..]),
            first_change(&pcm[LONG_TURN - CHANGE_WINDOW..])
        );
    }

    #[test]
    fn silence_tones_and_short_sounds_do_not_form_people() {
        let mut t = SpeakerTracker::default();
        let tone: Vec<_> = (0..32000)
            .map(|i| (TAU * 200. * i as f64 / 16000.).sin() as f32)
            .collect();
        assert_eq!(t.observe(&[0.; 16000]), None);
        assert_eq!(t.observe(&tone), None);
        assert_eq!(t.observe(&vowel(140., 4.)[..3200]), None);
        assert_eq!(t.observe(&[f32::NAN; 16000]), None);
        assert!(t.groups.is_empty());
    }

    #[test]
    fn acoustic_labels_survive_gain_and_non_alternating_turns_but_not_sessions() {
        let mut t = SpeakerTracker::default();
        let a = vowel(145., 5.);
        let b = vowel(260., 13.);
        let quiet = a.iter().map(|v| v * 0.1).collect::<Vec<_>>();
        assert_eq!(t.observe(&a), Some(1));
        assert_eq!(t.observe(&quiet), Some(1));
        assert_eq!(t.observe(&b), Some(2));
        assert_eq!(t.observe(&a), Some(1));
        assert_eq!(t.observe(&b), Some(2));
        assert_eq!(SpeakerTracker::default().observe(&b), Some(1));
    }
}
