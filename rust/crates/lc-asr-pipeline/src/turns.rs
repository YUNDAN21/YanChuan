//! Turn boundaries should follow speech, not the decoder's read size. Keep
//! the source timeline, samples and final position exact, including on replay.
use lc_asr_core::{AudioChunk, AudioChunks, AudioData, Result, SAMPLE_RATE};
use std::collections::VecDeque;

pub(crate) fn turns(mut chunks: AudioChunks<'_>, max_seconds: f64) -> AudioChunks<'_> {
    // Read at most one window ahead. The decoder's "pause" may be a
    // 100 ms hesitation inside a word. Recheck that join with both sides.
    let mut pending: Option<AudioChunk> = None;
    let mut ready = VecDeque::new();
    Box::new(std::iter::from_fn(move || {
        loop {
            if let Some(next) = ready.pop_front() {
                return Some(Ok(next));
            }
            let Some(next) = chunks.next() else {
                return pending.take().map(Ok);
            };
            let next = match next {
                Ok(chunk) => chunk,
                Err(error) => return Some(Err(error)),
            };
            let rows = match regroup(pending.take(), next, max_seconds) {
                Ok(rows) => rows,
                Err(error) => return Some(Err(error)),
            };
            ready.extend(rows);
            if ready
                .back()
                .is_some_and(|last| last.boundary != "end" && last.end - last.start < max_seconds)
            {
                pending = ready.pop_back();
            }
        }
    }))
}

fn regroup(previous: Option<AudioChunk>, chunk: AudioChunk, limit: f64) -> Result<Vec<AudioChunk>> {
    let Some(left) = previous else {
        return split(chunk);
    };
    if left.end == chunk.start {
        let mut pcm = left.audio.samples().to_vec();
        pcm.extend_from_slice(chunk.audio.samples());
        let duration = chunk.end - left.start;
        if (duration - pcm.len() as f64 / f64::from(SAMPLE_RATE)).abs()
            <= 1.0 / f64::from(SAMPLE_RATE)
        {
            let joined = AudioChunk {
                start: left.start,
                end: chunk.end,
                boundary: chunk.boundary.clone(),
                audio: AudioData::from_pcm16k(pcm, Some(duration))?,
            };
            let rows = split(joined)?;
            if rows.iter().all(|row| row.end - row.start <= limit) {
                return Ok(rows);
            }
        }
    }
    let mut rows = vec![left];
    rows.extend(split(chunk)?);
    Ok(rows)
}

fn split(chunk: AudioChunk) -> Result<Vec<AudioChunk>> {
    const STEP: usize = SAMPLE_RATE as usize / 100;
    let samples = chunk.audio.samples();
    let energy: Vec<_> = samples
        .chunks_exact(STEP)
        .map(|frame| frame.iter().map(|v| v * v).sum::<f32>() / STEP as f32)
        .collect();
    let peak = energy.iter().copied().fold(0., f32::max);
    // A fixed fraction of peak power can fall below a steady noise floor.
    // Estimate that floor from this bounded window, never across a checkpoint.
    let mut powers = energy.clone();
    let low = powers.len() / 12;
    let noise = if powers.is_empty() {
        0.
    } else {
        *powers.select_nth_unstable_by(low, f32::total_cmp).1
    };
    let floor = (peak * 0.00015)
        .max(1e-7)
        .max((noise * 1.7).min(peak * 0.04));
    let mut background = lc_asr_segment::TurnPause::default();
    let mut quiet = 0;
    let mut active = 0;
    let mut gap = false;
    let mut varying = 0;
    let mut cuts = Vec::new();
    for (i, &power) in energy.iter().enumerate() {
        let frame = &samples[i * STEP..(i + 1) * STEP];
        let background_only = background.observe(frame);
        // Ignore an isolated energy spike in sustained background noise.
        let quiet_neighbors = i > 0
            && i + 1 < energy.len()
            && energy[i - 1] < floor
            && energy[i + 1] < floor
            && power < 2. * floor;
        if power < floor || quiet_neighbors || background_only {
            quiet += 1;
            gap |= background.gap().is_some();
            continue;
        }
        // Only sustained varying speech can precede a short turn gap.
        if (quiet >= 45 && active >= 40) || (gap && varying >= 65) {
            cuts.push((i - quiet / 2) * STEP);
            active = 0;
            varying = 0;
        }
        quiet = 0;
        gap = false;
        active += 1;
        let mean = frame.iter().sum::<f32>() / STEP as f32;
        if power - mean * mean > 1e-7 {
            varying += 1;
        }
    }
    if active < 20 {
        cuts.pop();
    }
    let mut cursor = 0;
    let mut extra = Vec::new();
    for bound in cuts.iter().copied().chain([samples.len()]) {
        while bound - cursor >= lc_asr_segment::LONG_TURN {
            let Some(mid) = lc_asr_segment::first_change(&samples[cursor..bound]) else {
                break;
            };
            cursor += mid;
            extra.push(cursor);
        }
        cursor = bound;
    }
    cuts.extend(extra.iter().copied());
    cuts.sort_unstable();
    if cuts.is_empty() {
        return Ok(vec![chunk]);
    }
    let mut rows = Vec::with_capacity(cuts.len() + 1);
    let mut offset = 0;
    let mut start = chunk.start;
    for limit in cuts.into_iter().chain([samples.len()]) {
        let last = limit == samples.len();
        let end = if last {
            chunk.end
        } else {
            chunk.start + limit as f64 / f64::from(SAMPLE_RATE)
        };
        rows.push(AudioChunk {
            start,
            end,
            boundary: if last {
                chunk.boundary.clone()
            } else if extra.binary_search(&limit).is_ok() {
                "speaker_change".into()
            } else {
                "speaker_pause".into()
            },
            audio: AudioData::from_pcm16k(&samples[offset..limit], Some(end - start))?,
        });
        offset = limit;
        start = end;
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_preserve_audio_and_the_exact_decoder_cursor() {
        let mut data = vec![0.2; 18000];
        data.extend(vec![0.; 12000]);
        data.extend(vec![0.4; 13000]);
        data.extend(vec![0.; 10000]);
        data.extend(vec![0.25; 12003]);
        let start = 12.000024;
        let end = start + data.len() as f64 / 16000.0 - 0.000017;
        let make = || AudioChunk {
            start,
            end,
            boundary: "end".into(),
            audio: AudioData::from_pcm16k(data.clone(), Some(end - start)).unwrap(),
        };
        let rows = split(make()).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].start, start);
        assert_eq!(rows[0].boundary, "speaker_pause");
        assert_eq!(rows[2].end, end);
        assert_eq!(rows[2].boundary, "end");
        assert!(rows.windows(2).all(|p| p[0].end == p[1].start));
        assert_eq!(
            rows.iter()
                .flat_map(|r| r.audio.samples().iter().copied())
                .collect::<Vec<_>>(),
            data
        );
        assert_eq!(rows, split(make()).unwrap());
    }

    #[test]
    fn a_decoder_pause_inside_a_turn_is_not_a_person_change() {
        let mut pcm = vec![0.15; 16000];
        pcm.extend([0.; 1600]);
        pcm.extend([0.13; 14000]);
        pcm.extend([0.; 13000]);
        pcm.extend([0.22; 24000]);
        let first = AudioChunk {
            start: 0.,
            end: 1.1,
            audio: AudioData::from_pcm16k(&pcm[..17600], None).unwrap(),
            boundary: "pause".into(),
        };
        let last = AudioChunk {
            start: 1.1,
            end: pcm.len() as f64 / 16000.,
            audio: AudioData::from_pcm16k(&pcm[17600..], None).unwrap(),
            boundary: "end".into(),
        };
        let rows = turns(Box::new([Ok(first), Ok(last)].into_iter()), 20.)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].end > 2.0 && rows[0].end <= 2.7);
        assert_eq!(rows[0].end, rows[1].start);
        assert_eq!(
            rows.iter()
                .flat_map(|v| v.audio.samples().iter().copied())
                .collect::<Vec<_>>(),
            pcm
        );
    }

    #[test]
    fn a_short_clean_gap_in_changing_speech_is_preserved() {
        let voice: Vec<_> = (0..20000).map(|i| (i as f32 * 0.12).sin() * 0.2).collect();
        let fixture = |silence| {
            let data = [voice.clone(), vec![silence; 2560], voice.clone()].concat();
            AudioChunk {
                start: 0.,
                end: data.len() as f64 / 16000.,
                audio: AudioData::from_pcm16k(data, None).unwrap(),
                boundary: "end".into(),
            }
        };
        assert_eq!(split(fixture(0.)).unwrap().len(), 2);
        assert_eq!(split(fixture(0.002)).unwrap().len(), 1);
    }

    #[test]
    fn steady_background_allows_a_pause_but_a_faint_phoneme_does_not() {
        let voice: Vec<_> = (0..20_000).map(|i| (i as f32 * 0.13).sin() * 0.2).collect();
        let mut seed = 128u32;
        let mut sample = |level| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as f32 / u32::MAX as f32 * 2. - 1.) * level
        };
        for (frames, level, expected) in
            [(20, 0.005, 2), (80, 0.03, 2), (5, 0.01, 1), (20, 0.15, 1)]
        {
            let mut data = vec![0.; 4800];
            data.extend_from_slice(&voice);
            data.extend(vec![0.; 160 * frames]);
            data.extend_from_slice(&voice);
            for x in &mut data {
                *x += sample(level);
            }
            let chunk = AudioChunk {
                start: 0.,
                end: data.len() as f64 / 16000.,
                audio: AudioData::from_pcm16k(data.clone(), None).unwrap(),
                boundary: "end".into(),
            };
            let pieces = split(chunk).unwrap();
            assert_eq!(pieces.len(), expected);
            assert_eq!(
                pieces
                    .iter()
                    .flat_map(|p| p.audio.samples().iter().copied())
                    .collect::<Vec<_>>(),
                data
            );
        }
        let faint: Vec<_> = voice[..2080].iter().map(|v| v * 0.001).collect();
        let data = [voice.clone(), faint, voice].concat();
        let chunk = AudioChunk {
            start: 0.,
            end: data.len() as f64 / 16000.,
            audio: AudioData::from_pcm16k(data, None).unwrap(),
            boundary: "end".into(),
        };
        assert_eq!(split(chunk).unwrap().len(), 1);
    }

    #[test]
    fn no_split_for_silence_or_short_breaks() {
        for mut data in [vec![0.; 64000], vec![0.1; 64000]] {
            data[18000..23000].fill(0.);
            let chunk = AudioChunk {
                start: 0.,
                end: 4.,
                boundary: "end".into(),
                audio: AudioData::from_pcm16k(data, None).unwrap(),
            };
            assert_eq!(split(chunk.clone()).unwrap(), vec![chunk]);
        }
    }
}
