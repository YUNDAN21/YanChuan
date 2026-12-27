//! A local source is a device, never a person's identity. Keep only frame
//! activity on the session clock. Re-reading a window must not count twice.
use parking_lot::Mutex;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioSource {
    Microphone,
    System,
    Mixed,
}

#[derive(Default)]
pub struct SourceTimeline {
    split: std::sync::atomic::AtomicBool,
    frames: Mutex<BTreeMap<u64, Option<AudioSource>>>,
}

const HZ: u64 = 20;
const FRAME: usize = 16_000 / HZ as usize;
const RETAIN: u64 = HZ * 1800;

impl SourceTimeline {
    pub(crate) fn mark_split(&self) {
        self.split.store(true, std::sync::atomic::Ordering::Release)
    }
    pub fn is_split(&self) -> bool {
        self.split.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn route(&self, id: u64) -> Option<AudioSource> {
        self.is_split().then_some(if id % 2 == 0 {
            AudioSource::Microphone
        } else {
            AudioSource::System
        })
    }
    /// Distinguish hosts without track observation from an observed session
    /// whose evidence for the requested interval is silent or expired.
    pub fn has_observations(&self) -> bool {
        !self.frames.lock().is_empty()
    }

    /// Both slices are time-aligned 16 kHz mono before mix-down.
    pub fn record(&self, start: f64, mic: &[f32], system: &[f32]) {
        if !start.is_finite() || start < 0. || mic.len() != system.len() {
            return;
        }
        let sample = (start * 16_000.).round() as u64;
        let first = sample.div_ceil(FRAME as u64);
        let skip = (first * FRAME as u64 - sample) as usize;
        if skip >= mic.len() {
            return;
        }
        let power = |pcm: &[f32]| pcm.iter().map(|x| x * x).sum::<f32>() / FRAME as f32;
        let observations: Vec<_> = mic[skip..]
            .chunks_exact(FRAME)
            .zip(system[skip..].chunks_exact(FRAME))
            .enumerate()
            .map(|(i, (a, b))| {
                let (m, s) = (power(a), power(b));
                // Require a 12 dB lead to suppress quiet bleed. Comparable inputs
                // indicate ambiguity, including echo, music and overlapping speech.
                let source = if !m.is_finite() || !s.is_finite() || m.max(s) < 1e-7 {
                    None
                } else if m > 16. * s {
                    Some(AudioSource::Microphone)
                } else if s > 16. * m {
                    Some(AudioSource::System)
                } else {
                    Some(AudioSource::Mixed)
                };
                (first + i as u64, source)
            })
            .collect();
        let mut frames = self.frames.lock();
        frames.extend(observations);
        if let Some((&last, _)) = frames.last_key_value() {
            while frames
                .first_key_value()
                .is_some_and(|(&t, _)| t + RETAIN <= last)
            {
                frames.pop_first();
            }
        }
    }

    /// Give no device label for short, silent, incomplete or expired evidence.
    pub fn classify(&self, start: f64, end: f64) -> Option<AudioSource> {
        if !start.is_finite() || !end.is_finite() || start < 0. || end <= start {
            return None;
        }
        let first = (start * HZ as f64).ceil() as u64;
        let last = (end * HZ as f64).floor() as u64;
        if last <= first {
            return None;
        }
        let (mut count, mut mic, mut system, mut both) = (0_u64, 0, 0, 0);
        for (_, frame) in self.frames.lock().range(first..last) {
            count += 1;
            match frame {
                Some(AudioSource::Microphone) => mic += 1,
                Some(AudioSource::System) => system += 1,
                Some(AudioSource::Mixed) => both += 1,
                None => {}
            }
        }
        let active = mic + system + both;
        if count * 5 < (last - first) * 4 || active < 4 {
            return None;
        }
        // Even a brief second turn inside a long sentence deserves review.
        let dominant = |n| n * 10 >= active * 9 && active - n < 5;
        Some(if dominant(mic) {
            AudioSource::Microphone
        } else if dominant(system) {
            AudioSource::System
        } else {
            AudioSource::Mixed
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_speech_keeps_its_channel_and_expired_evidence_stays_unknown() {
        let t = SourceTimeline::default();
        assert!(!t.has_observations());
        let quiet = [0.0006; 16000];
        let silent = [0.; 16000];
        t.record(0., &quiet, &silent);
        t.record(1., &silent, &quiet);
        assert_eq!(t.classify(0., 1.), Some(AudioSource::Microphone));
        assert_eq!(t.classify(1., 2.), Some(AudioSource::System));
        t.record(1900., &silent, &silent);
        assert_eq!(t.classify(0., 1.), None);
        assert!(t.has_observations());
    }

    #[test]
    fn distinguish_tracks_without_double_counting_or_using_stale_frames() {
        let t = SourceTimeline::default();
        let a = vec![0.1; 16_000];
        let quiet = vec![0.; 16_000];
        let leak = vec![0.01; 16_000];
        t.record(0., &a, &quiet);
        t.record(0., &a, &quiet);
        t.record(1., &leak, &a);
        t.record(2., &a, &a);
        t.record(3., &quiet, &quiet);
        assert_eq!(t.classify(0., 1.), Some(AudioSource::Microphone));
        assert_eq!(t.classify(1., 2.), Some(AudioSource::System));
        assert_eq!(t.classify(0.5, 1.5), Some(AudioSource::Mixed));
        assert_eq!(t.classify(2., 3.), Some(AudioSource::Mixed));
        assert_eq!(t.classify(3., 4.), None);
        assert_eq!(t.classify(0., 0.1), None);
        assert_eq!(t.classify(1., 10.), None);
        t.record(1900., &a, &quiet);
        assert_eq!(t.classify(0., 1.), None);
    }
}
