#[path = "common/temp.rs"]
mod temp;

use std::io;
use std::sync::Arc;

use lc_asr_core::Result;
use lc_asr_dsp::to_16k;
use lc_capture::{
    AudioSink, Backlog, CapturedBlock, PcmSpool, RecordingBacklog, RecordingReceiver, mix_samples,
    overlapping,
};
use lc_pycompat::round_half_even_i64;
use parking_lot::Mutex;
use temp::TempDir;

fn track(rate: u32, blocks: usize) -> Vec<(f64, Vec<f32>)> {
    let mut state = 20_u32;
    let mut random = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        f64::from(state) / f64::from(u32::MAX)
    };
    let mut offset = 0.0;
    (0..blocks)
        .map(|_| {
            let samples = (0..1024).map(|_| (random() - 0.5) as f32).collect();
            let block = (offset, samples);
            offset += 1024.0 / f64::from(rate) + (random() - 0.5) * 0.004;
            block
        })
        .collect()
}

#[test]
fn test_backward_scan_selects_exactly_the_overlapping_blocks() {
    let blocks: Vec<_> = track(48000, 400)
        .into_iter()
        .map(|(offset, samples)| CapturedBlock::new(offset, 48000, samples))
        .collect();
    let end = blocks.last().unwrap().end_seconds();
    for (start, stop) in [
        (0.0, 0.5),
        (3.1, 4.2),
        (end - 1.0, end),
        (end - 0.1, end + 1.0),
        (end, end + 1.0),
    ] {
        let expected: Vec<_> = blocks
            .iter()
            .filter(|block| block.offset_seconds() < stop && block.end_seconds() > start)
            .map(CapturedBlock::offset_seconds)
            .collect();
        let selected: Vec<_> = overlapping(blocks.iter(), start, stop)
            .into_iter()
            .map(CapturedBlock::offset_seconds)
            .collect();
        assert_eq!(selected, expected);
    }
}

#[test]
fn test_cached_resampling_matches_per_block_resampling() {
    let raw = track(44100, 120);
    let blocks = [raw
        .iter()
        .map(|(offset, samples)| CapturedBlock::new(*offset, 44100, samples.clone()))
        .collect::<Vec<_>>()];
    let (start, duration) = (0.7, 1.3);
    let mut reference = vec![0.0_f32; round_half_even_i64(duration * 16000.0) as usize];
    for (offset, raw) in &raw {
        if *offset >= start + duration || offset + raw.len() as f64 / 44100.0 <= start {
            continue;
        }
        let pcm = to_16k(raw, 44100);
        let position = round_half_even_i64((offset - start) * 16000.0);
        let skipped = (-position).max(0) as usize;
        let begin = position.max(0) as usize;
        for (out, sample) in reference
            .iter_mut()
            .skip(begin)
            .zip(pcm.iter().skip(skipped))
        {
            *out += *sample;
        }
    }
    let first = mix_samples(&blocks, duration, start, false);
    std::thread::scope(|scope| {
        let second = scope
            .spawn(|| {
                let block = &blocks[0][32];
                assert!(std::ptr::eq(block.pcm16k(), block.pcm16k()));
                mix_samples(&blocks, duration, start, false)
            })
            .join()
            .unwrap();
        assert_eq!(first, second);
    });
    assert_eq!(
        first,
        reference
            .into_iter()
            .map(|x| x.clamp(-1.0, 1.0))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_spool_reads_back_audio_after_writing_ends_and_deletes_it_on_close() {
    let dir = TempDir::new();
    let spool = PcmSpool::new(Some(dir.path().into()));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    for value in [0.1, -0.2, 0.3] {
        spool.append(&vec![value; 16000]).unwrap();
    }
    spool.finish().unwrap();
    assert_eq!(spool.duration(), 3.0);
    assert!(
        spool
            .samples(1.0, 2.0)
            .unwrap()
            .iter()
            .all(|value| (value + 0.2).abs() < 1e-4)
    );
    assert!(
        spool
            .samples(2.5, 3.0)
            .unwrap()
            .iter()
            .all(|value| (value - 0.3).abs() < 1e-4)
    );
    let missing = spool.samples(2.5, 3.5).unwrap_err();
    assert_eq!(missing.code, "capture_backlog");
    assert_eq!(missing.message, "临时音频中没有这段录音。");
    for (start, end) in [(f64::NAN, 1.0), (0.0, f64::NAN), (0.0, f64::INFINITY)] {
        assert_eq!(spool.samples(start, end).unwrap_err(), missing);
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    spool.close();
    spool.append(&vec![0.0; 16000]).unwrap();
    assert_eq!(spool.duration(), 0.0);
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn spool_is_deleted_when_windows_closes_the_process_handles() {
    const DIRECTORY: &str = "LC_SPOOL_EXIT_TEST_DIRECTORY";
    if let Some(directory) = std::env::var_os(DIRECTORY) {
        let directory = std::path::PathBuf::from(directory);
        let spool = PcmSpool::new(Some(directory.clone()));
        spool.append(&[0.1; 16]).unwrap();
        assert_eq!(directory.read_dir().unwrap().count(), 1);
        // Skip Rust destructors to exercise the operating system's handle cleanup.
        std::process::exit(0);
    }

    let dir = TempDir::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "spool_is_deleted_when_windows_closes_the_process_handles",
        ])
        .env(DIRECTORY, dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn test_disk_failure_disables_the_spool_instead_of_failing_capture() {
    let dir = TempDir::new();
    let missing = dir.path().join("missing");
    let spool = PcmSpool::new(Some(missing.clone()));
    spool.append(&[0.1; 32]).unwrap();
    std::fs::create_dir(&missing).unwrap();
    spool.append(&[0.1; 32]).unwrap();
    assert_eq!(spool.duration(), 0.0);
    assert_eq!(spool.samples(0.0, 1.0).unwrap_err().code, "capture_backlog");
    assert_eq!(missing.read_dir().unwrap().count(), 0);
    spool.finish().unwrap();
    spool.close();
}

#[derive(Default)]
struct Writer {
    bytes: Mutex<Vec<u8>>,
    finished: Mutex<usize>,
}

impl RecordingReceiver for Writer {
    fn append_pcm(&self, pcm: &[u8]) -> io::Result<()> {
        self.bytes.lock().extend_from_slice(pcm);
        Ok(())
    }
    fn finish(&self) -> io::Result<()> {
        *self.finished.lock() += 1;
        Ok(())
    }
}

#[test]
fn test_tee_preserves_spool_read_after_stop_and_release() {
    let dir = TempDir::new();
    let writer = Arc::new(Writer::default());
    let tee = RecordingBacklog::new(
        Arc::new(PcmSpool::new(Some(dir.path().into()))),
        writer.clone(),
    );
    let source: Vec<_> = (0..16000)
        .map(|i| (f64::from(i) * (1.6 / 15999.0) - 0.8) as f32)
        .collect();
    tee.append(&source).unwrap();
    tee.finish().unwrap();
    assert_eq!(tee.duration(), 1.0);
    assert_eq!(*writer.finished.lock(), 1);
    let decoded: Vec<_> = writer
        .bytes
        .lock()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32768.0)
        .collect();
    assert_eq!(tee.samples(0.0, 1.0).unwrap(), decoded);
    tee.close().unwrap();
    tee.close().unwrap();
    assert_eq!(*writer.finished.lock(), 3);
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

struct FailingBacklog;

impl AudioSink for FailingBacklog {
    fn duration(&self) -> f64 {
        0.0
    }
    fn append(&self, _: &[f32]) -> io::Result<()> {
        unreachable!()
    }
    fn samples(&self, _: f64, _: f64) -> Result<Vec<f32>> {
        unreachable!()
    }
    fn finish(&self) -> io::Result<()> {
        Err(io::Error::other("finish failed"))
    }
}

impl Backlog for FailingBacklog {
    fn close(&self) -> io::Result<()> {
        Err(io::Error::other("close failed"))
    }
}

#[test]
fn tee_finishes_the_receiver_even_when_the_backlog_fails() {
    let writer = Arc::new(Writer::default());
    let tee = RecordingBacklog::new(Arc::new(FailingBacklog), writer.clone());
    assert_eq!(tee.finish().unwrap_err().to_string(), "finish failed");
    assert_eq!(tee.close().unwrap_err().to_string(), "close failed");
    assert_eq!(*writer.finished.lock(), 2);
}

#[test]
fn consumed_parts_are_reclaimed_without_rebasing_backlog_or_cutting_recording() {
    let dir = TempDir::new();
    let writer = Arc::new(Writer::default());
    let tee = RecordingBacklog::new(
        Arc::new(PcmSpool::new(Some(dir.path().into()))),
        writer.clone(),
    );
    let parts = || dir.path().read_dir().unwrap().count();
    for second in 0..185 {
        tee.append(&vec![if second % 2 == 0 { 0.25 } else { -0.5 }; 16000])
            .unwrap();
    }
    assert_eq!(parts(), 4);
    tee.release_before(94.0);
    assert_eq!(parts(), 3);
    assert_eq!(tee.duration(), 185.0);
    assert!(tee.samples(59.0, 60.0).is_err());
    let pcm = tee.samples(119.5, 120.5).unwrap();
    assert!(pcm[..8000].iter().all(|x| (*x + 0.5).abs() < 1e-4));
    assert!(pcm[8000..].iter().all(|x| (*x - 0.25).abs() < 1e-4));
    tee.release_before(180.0);
    assert_eq!(parts(), 1);
    tee.append(&[0.0; 16000]).unwrap();
    tee.finish().unwrap();
    assert_eq!(writer.bytes.lock().len(), 186 * 32000);
    tee.close().unwrap();
    assert_eq!(parts(), 0);
}
