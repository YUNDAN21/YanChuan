use std::sync::OnceLock;

use lc_asr_core::SAMPLE_RATE;
use lc_asr_dsp::to_16k;
use lc_pycompat::round_half_even_i64;

#[derive(Debug)]
pub struct CapturedBlock {
    offset_seconds: f64,
    sample_rate: u32,
    samples: Vec<f32>,
    pcm16k: OnceLock<Vec<f32>>,
}

impl CapturedBlock {
    pub fn new(offset_seconds: f64, sample_rate: u32, samples: Vec<f32>) -> Self {
        Self {
            offset_seconds,
            sample_rate,
            samples,
            pcm16k: OnceLock::new(),
        }
    }

    pub fn offset_seconds(&self) -> f64 {
        self.offset_seconds
    }

    pub fn end_seconds(&self) -> f64 {
        self.offset_seconds + self.samples.len() as f64 / f64::from(self.sample_rate)
    }

    pub fn pcm16k(&self) -> &[f32] {
        self.pcm16k
            .get_or_init(|| to_16k(&self.samples, self.sample_rate))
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
