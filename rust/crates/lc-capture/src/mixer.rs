use std::sync::OnceLock;

use lc_asr_core::SAMPLE_RATE;
use lc_asr_dsp::{context_16k, to_16k};
use lc_pycompat::round_half_even_i64;

#[derive(Debug)]
pub struct CapturedBlock {
    offset_seconds: f64,
    sample_rate: u32,
    samples: Vec<f32>,
    pcm16k: OnceLock<Vec<f32>>,
    packet: Option<Packet>,
}

// A device packet is a slice of a continuous signal. Zero padding every
// packet instead of just the ends of the stream creates a 100 Hz buzz.
#[derive(Debug, Default)]
struct Packet {
    left: Vec<f32>,
    right: OnceLock<Vec<f32>>,
    // A live window may reach the newest packet before its successor arrives.
    // Never let that provisional boundary enter the completed recording.
    provisional: OnceLock<Vec<f32>>,
}

impl CapturedBlock {
    pub fn new(offset_seconds: f64, sample_rate: u32, samples: Vec<f32>) -> Self {
        Self {
            offset_seconds,
            sample_rate,
            samples,
            pcm16k: OnceLock::new(),
            packet: None,
        }
    }

    pub(crate) fn captured(
        previous: Option<&Self>,
        offset: f64,
        rate: u32,
        samples: Vec<f32>,
    ) -> Self {
        let mut block = Self::new(offset, rate, samples);
        if rate == SAMPLE_RATE || rate == 0 {
            return block;
        }
        let mut packet = Packet::default();
        if let Some(prev) = previous
            && prev.sample_rate == rate
            && (prev.end_seconds() - offset).abs() * f64::from(rate) < 0.5
            && let Some(context) = &prev.packet
        {
            let (guard, period) = context_16k(rate);
            let next = &block.samples[..guard.min(block.samples.len())];
            let _ = context.right.set(next.to_vec());
            // Remove only whole filter periods, even for 44.1 kHz or packets
            // of varying length. Keep enough past samples for the first tap.
            let n = context.left.len() + prev.samples.len();
            let skip = n.saturating_sub(guard) / period * period;
            packet
                .left
                .extend_from_slice(&context.left[skip.min(context.left.len())..]);
            packet
                .left
                .extend_from_slice(&prev.samples[skip.saturating_sub(context.left.len())..]);
        }
        block.packet = Some(packet);
        block
    }

    pub fn offset_seconds(&self) -> f64 {
        self.offset_seconds
    }

    pub fn end_seconds(&self) -> f64 {
        self.offset_seconds + self.samples.len() as f64 / f64::from(self.sample_rate)
    }

    pub fn pcm16k(&self) -> &[f32] {
        let Some(packet) = &self.packet else {
            return self
                .pcm16k
                .get_or_init(|| to_16k(&self.samples, self.sample_rate));
        };
        let (cache, right): (_, &[f32]) = match packet.right.get() {
            Some(next) => (&self.pcm16k, next),
            None => (&packet.provisional, &[]),
        };
        cache.get_or_init(|| {
            let padded = [packet.left.as_slice(), self.samples.as_slice(), right].concat();
            let all = to_16k(&padded, self.sample_rate);
            let frame = |t: f64| round_half_even_i64(t * f64::from(SAMPLE_RATE));
            let origin =
                self.offset_seconds - packet.left.len() as f64 / f64::from(self.sample_rate);
            let start = (frame(self.offset_seconds) - frame(origin)).max(0) as usize;
            let end = (frame(self.end_seconds()) - frame(origin)).max(0) as usize;
            all[start.min(all.len())..end.min(all.len())].to_vec()
        })
    }
}

/// Tracks are in capture order. Snapshot only the blocks that might overlap the window.
pub fn overlapping<T: AsRef<CapturedBlock> + Clone>(
    track: impl DoubleEndedIterator<Item = T>,
    start_seconds: f64,
    end_seconds: f64,
) -> Vec<T> {
    let mut selected = Vec::new();
    for block in track.rev() {
        if block.as_ref().end_seconds() <= start_seconds {
            break;
        }
        if block.as_ref().offset_seconds < end_seconds {
            selected.push(block);
        }
    }
    selected.reverse();
    selected
}

impl AsRef<CapturedBlock> for CapturedBlock {
    fn as_ref(&self) -> &CapturedBlock {
        self
    }
}

pub fn mix_samples<T: AsRef<CapturedBlock>>(
    tracks: &[impl AsRef<[T]>],
    duration_seconds: f64,
    start_seconds: f64,
    active_gain: bool,
) -> Vec<f32> {
    let length = round_half_even_i64(duration_seconds * f64::from(SAMPLE_RATE)).max(1) as usize;
    let mut mixed = vec![0.0; length];
    let gain = if active_gain {
        1.0
    } else {
        (1.0 / tracks.len().max(1) as f64) as f32
    };
    let mut coverage = active_gain.then(|| vec![0_u8; length]);
    for track in tracks {
        let mut present = active_gain.then(|| vec![false; length]);
        for block in track.as_ref() {
            let block = block.as_ref();
            if block.offset_seconds >= start_seconds + duration_seconds
                || block.end_seconds() <= start_seconds
            {
                continue;
            }
            let pcm = block.pcm16k();
            let offset = round_half_even_i64(
                (block.offset_seconds - start_seconds) * f64::from(SAMPLE_RATE),
            );
            let first_sample = offset.saturating_neg().max(0) as usize;
            let start = offset.max(0) as usize;
            // Resampling rounds each block up. On the capture timeline,
            // adjacent blocks must share a single rounded sample boundary.
            let end = if active_gain {
                round_half_even_i64((block.end_seconds() - start_seconds) * f64::from(SAMPLE_RATE))
                    .max(0) as usize
            } else {
                length
            };
            let count = pcm
                .len()
                .saturating_sub(first_sample)
                .min(length.min(end).saturating_sub(start));
            if count == 0 {
                continue;
            }
            for (out, sample) in mixed[start..start + count]
                .iter_mut()
                .zip(&pcm[first_sample..first_sample + count])
            {
                *out += *sample * gain;
            }
            if let Some(present) = &mut present {
                present[start..start + count].fill(true);
            }
        }
        if let (Some(coverage), Some(present)) = (&mut coverage, present) {
            for (count, present) in coverage.iter_mut().zip(present) {
                *count = count.wrapping_add(u8::from(present));
            }
        }
    }
    if let Some(coverage) = coverage {
        for (out, count) in mixed.iter_mut().zip(coverage) {
            *out /= f32::from(count.max(1));
        }
    }
    for out in &mut mixed {
        *out = out.clamp(-1.0, 1.0);
    }
    mixed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_edges_match_continuous_capture_across_windows() {
        for (rate, size) in [
            (48000, 480),
            (44100, 441),
            (44100, 1024),
            (48000, 512),
            (8000, 80),
        ] {
            let samples: Vec<_> = (0..rate)
                .map(|i| {
                    let t = (i as f32) / rate as f32;
                    0.2 * (t * 1256.).sin() + 0.1 * (t * 7622.).cos()
                })
                .collect();
            let mut track = Vec::new();
            for (i, data) in samples.chunks(size).enumerate() {
                let block = CapturedBlock::captured(
                    track.last(),
                    (i * size) as f64 / rate as f64,
                    rate,
                    data.to_vec(),
                );
                let _ = block.pcm16k();
                track.push(block);
            }
            let output: Vec<_> = (0..10)
                .flat_map(|i| mix_samples(std::slice::from_ref(&track), 0.1, i as f64 / 10., true))
                .collect();
            let reference = to_16k(&samples, rate);
            assert_eq!(output.len(), reference.len());
            for (i, (a, b)) in output.iter().zip(reference).enumerate() {
                assert!((a - b).abs() < 1e-6, "{rate}/{size} at {i}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn discontinuity_does_not_carry_filter_history() {
        let first = CapturedBlock::captured(None, 0., 48000, vec![0.5; 480]);
        for (start, rate) in [(0.03, 48000), (0.01, 44100)] {
            let next = CapturedBlock::captured(Some(&first), start, rate, vec![0.; 441]);
            assert!(next.pcm16k().iter().all(|&x| x == 0.));
            assert!(first.packet.as_ref().unwrap().right.get().is_none());
        }
    }

    #[test]
    fn mixing_resamples_only_intersecting_blocks_and_reuses_each_cache() {
        let tracks = [[
            CapturedBlock::new(0.0, 8000, vec![0.1; 1000]),
            CapturedBlock::new(0.125, 8000, vec![0.2; 1000]),
            CapturedBlock::new(0.25, 8000, vec![0.3; 1000]),
            CapturedBlock::new(0.375, 8000, vec![0.4; 1000]),
        ]];
        let blocks = &tracks[0];
        let first = mix_samples(&tracks, 0.25, 0.125, true);
        assert!(blocks[0].pcm16k.get().is_none());
        assert!(blocks[3].pcm16k.get().is_none());
        let cached = [
            blocks[1].pcm16k.get().unwrap().as_ptr(),
            blocks[2].pcm16k.get().unwrap().as_ptr(),
        ];
        let second = std::thread::scope(|scope| {
            scope
                .spawn(|| mix_samples(&tracks, 0.25, 0.125, true))
                .join()
                .unwrap()
        });
        assert_eq!(first, second);
        assert_eq!(
            cached,
            [blocks[1].pcm16k().as_ptr(), blocks[2].pcm16k().as_ptr()]
        );
        assert!(blocks[0].pcm16k.get().is_none());
        assert!(blocks[3].pcm16k.get().is_none());
    }
}
