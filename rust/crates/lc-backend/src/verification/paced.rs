use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::num::NonZeroU64;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lc_asr_core::{
    AsrError, AudioData, AudioSource, FileDecoder, Result, SAMPLE_RATE, validated_pcm,
};
use lc_capture::{
    Capture, CaptureState, CaptureStatus, Clock, RecordingReceiver, StoppableCapture,
};
use lc_pycompat::round_half_even;
use parking_lot::Mutex;

use super::recording_bytes;

const BLOCK_FRAMES: usize = SAMPLE_RATE as usize;
const DECODE_SECONDS: f64 = 0.5;
const MAX_WINDOW_FRAMES: u64 = 16 * SAMPLE_RATE as u64;

/// A read-only 16 kHz source shared by all replays in the process.
pub struct PacedFile {
    file: Mutex<File>,
    offset: u64,
    encoding: Encoding,
    frames: u64,
    total_frames: u64,
    speed: Option<f64>,
}

#[derive(Clone, Copy)]
enum Encoding {
    Pcm16,
    Float32,
}

impl PacedFile {
    pub fn open(
        path: &Path,
        decoder: &dyn FileDecoder,
        speed: Option<f64>,
        loops: NonZeroU64,
    ) -> Result<Self> {
        if speed.is_some_and(|speed| !speed.is_finite() || speed <= 0.0) {
            return Err(AsrError::new("invalid_options", "回放倍速须为有限正数。"));
        }
        let mut input = File::open(path).map_err(|_| invalid_file())?;
        let (file, offset, encoding, frames) = match pcm16_data(&mut input) {
            Ok(Some((offset, frames))) => {
                if frames < SAMPLE_RATE as u64 / 10 {
                    return Err(AsrError::new("audio_too_short", "音频至少需要 0.1 秒。"));
                }
                (input, offset, Encoding::Pcm16, frames)
            }
            // The existing decoder handles other WAV layouts and FLAC.
            _ => {
                // Drop the shared resampler's thread-local filter cache before playback.
                let (scratch, frames) = std::thread::scope(|scope| {
                    scope.spawn(|| decode_to_disk(path, decoder)).join()
                })
                .map_err(|_| invalid_file())??;
                (scratch, 0, Encoding::Float32, frames)
            }
        };
        let total_frames = frames
            .checked_mul(loops.get())
            .filter(|&frames| frames <= 1_u64 << f64::MANTISSA_DIGITS)
            .ok_or_else(|| AsrError::new("invalid_options", "循环回放的样本数过大。"))?;
        Ok(Self {
            file: Mutex::new(file),
            offset,
            encoding,
            frames,
            total_frames,
            speed,
        })
    }

    pub fn capture(
        self: &Arc<Self>,
        recording: Option<Arc<dyn RecordingReceiver>>,
        clock: Arc<dyn Clock>,
    ) -> PacedFileCapture {
        PacedFileCapture {
            source: self.clone(),
            clock,
            timing: Mutex::new(Timing::Ready),
            recording: Mutex::new(RecordingProgress {
                receiver: recording,
                through: 0,
            }),
        }
    }

    fn read(&self, start: u64, end: u64) -> Result<Vec<f32>> {
        let mut samples = Vec::with_capacity((end - start) as usize);
        let mut file = self.file.lock();
        let mut bytes = [0; BLOCK_FRAMES * 4];
        let width = match self.encoding {
            Encoding::Pcm16 => 2,
            Encoding::Float32 => 4,
        };
        let mut position = start;
        while position < end {
            let offset = position % self.frames;
            let count = (end - position)
                .min(self.frames - offset)
                .min(BLOCK_FRAMES as u64) as usize;
            let bytes = &mut bytes[..count * width as usize];
            file.seek(SeekFrom::Start(self.offset + offset * width))
                .and_then(|_| file.read_exact(bytes))
                .map_err(|_| invalid_file())?;
            match self.encoding {
                Encoding::Pcm16 => samples.extend(
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&sample| f32::from(i16::from_le_bytes(sample)) / 32768.0),
                ),
                Encoding::Float32 => samples.extend(
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&sample| f32::from_le_bytes(sample)),
                ),
            }
            position += count as u64;
        }
        Ok(samples)
    }
}

/// File-backed capture with per-session timing and optional meeting recording.
pub struct PacedFileCapture {
    source: Arc<PacedFile>,
    clock: Arc<dyn Clock>,
    timing: Mutex<Timing>,
    recording: Mutex<RecordingProgress>,
}

enum Timing {
    Ready,
    Running(f64),
    Stopped(f64),
    Failed(f64),
}

struct RecordingProgress {
    receiver: Option<Arc<dyn RecordingReceiver>>,
    through: u64,
}

impl PacedFileCapture {
    fn total_seconds(&self) -> f64 {
        self.source.total_frames as f64 / f64::from(SAMPLE_RATE)
    }

    fn elapsed_audio(&self, since: f64) -> f64 {
        self.source.speed.map_or(self.total_seconds(), |speed| {
            ((self.clock.now() - since).max(0.0) * speed).min(self.total_seconds())
        })
    }

    fn frame(seconds: f64) -> u64 {
        round_half_even(seconds * f64::from(SAMPLE_RATE)) as u64
    }

    fn write_recording(&self, duration: f64) -> Result<()> {
        let target = Self::frame(duration).min(self.source.total_frames);
        let mut recording = self.recording.lock();
        while let Some(receiver) = &recording.receiver {
            if recording.through >= target {
                break;
            }
            let end = target.min(recording.through + BLOCK_FRAMES as u64);
            let samples = self.source.read(recording.through, end)?;
            let pcm = match self.source.encoding {
                Encoding::Pcm16 => samples
                    .iter()
                    .flat_map(|sample| ((sample * 32768.0) as i16).to_le_bytes())
                    .collect(),
                Encoding::Float32 => recording_bytes(&samples),
            };
            if receiver.append_pcm(&pcm).is_err() {
                // The service reports recording write failures and finalizes the WAV.
                recording.receiver = None;
                break;
            }
            recording.through = end;
        }
        Ok(())
    }
}

impl Capture for PacedFileCapture {
    fn start(&self) -> Result<()> {
        let mut timing = self.timing.lock();
        if matches!(*timing, Timing::Ready) {
            *timing = Timing::Running(self.clock.now());
        }
        Ok(())
    }

    fn status(&self) -> CaptureStatus {
        let mut timing = self.timing.lock();
        let (state, duration) = match *timing {
            Timing::Ready => (CaptureState::Stopped, 0.0),
            Timing::Running(since) => {
                let duration = self.elapsed_audio(since);
                if duration >= self.total_seconds() {
                    *timing = Timing::Stopped(duration);
                    (CaptureState::Stopped, duration)
                } else {
                    (CaptureState::Recording, duration)
                }
            }
            Timing::Stopped(duration) => (CaptureState::Stopped, duration),
            Timing::Failed(duration) => (CaptureState::Error, duration),
        };
        CaptureStatus::new(state, duration)
    }

    fn heartbeat(&self) {
        let duration = self.status().duration_seconds;
        if self.write_recording(duration).is_err() {
            *self.timing.lock() = Timing::Failed(duration);
        }
    }

    fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        let invalid_window = || AsrError::new("invalid_audio_window", "音频窗口无效。");
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end < start {
            return Err(invalid_window());
        }
        let available = Self::frame(self.status().duration_seconds);
        let start = Self::frame(start).min(available);
        let end = Self::frame(end).min(available);
        if end - start > MAX_WINDOW_FRAMES {
            return Err(invalid_window());
        }
        AudioData::from_pcm16k(self.source.read(start, end)?, None)
    }

    fn stop(&self) -> Result<()> {
        self.request_stop();
        self.write_recording(self.status().duration_seconds)
    }

    fn as_stoppable(&self) -> Option<&dyn StoppableCapture> {
        Some(self)
    }
}

impl StoppableCapture for PacedFileCapture {
    fn request_stop(&self) {
        let mut timing = self.timing.lock();
        match *timing {
            Timing::Ready => *timing = Timing::Stopped(0.0),
            Timing::Running(since) => *timing = Timing::Stopped(self.elapsed_audio(since)),
            Timing::Stopped(_) | Timing::Failed(_) => {}
        }
    }
}

// Find the data chunk without allocating or assuming a 44-byte header.
fn pcm16_data(file: &mut File) -> io::Result<Option<(u64, u64)>> {
    let size = file.metadata()?.len();
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Ok(None);
    }
    let mut offset = 12;
    let mut expected_format = false;
    while size.saturating_sub(offset) >= 8 {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
        offset += 8;
        match &chunk[..4] {
            b"fmt " if length >= 16 => {
                let mut format = [0; 16];
                file.read_exact(&mut format)?;
                expected_format =
                    format[..8] == [1, 0, 1, 0, 0x80, 0x3e, 0, 0] && format[12..] == [2, 0, 16, 0];
            }
            b"fmt " => return Ok(None),
            b"data" if expected_format => {
                return Ok(Some((offset, length.min(size - offset) / 2)));
            }
            b"data" => return Ok(None),
            _ => {}
        }
        offset += length + length % 2;
        file.seek(SeekFrom::Start(offset))?;
    }
    Ok(None)
}

fn decode_to_disk(path: &Path, decoder: &dyn FileDecoder) -> Result<(File, u64)> {
    let mut scratch = BufWriter::new(scratch_file().map_err(|_| scratch_error())?);
    let mut frames = 0;
    for chunk in decoder.chunks(AudioSource::Path(path), DECODE_SECONDS) {
        let audio = chunk?.audio;
        for sample in audio.samples() {
            scratch
                .write_all(&sample.to_le_bytes())
                .map_err(|_| scratch_error())?;
        }
        frames += audio.samples().len() as u64;
    }
    if frames == 0 {
        validated_pcm(&[], false)?;
    }
    Ok((scratch.into_inner().map_err(|_| scratch_error())?, frames))
}

fn scratch_file() -> io::Result<File> {
    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    options.custom_flags(0x0400_0000); // FILE_FLAG_DELETE_ON_CLOSE
    loop {
        let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("yanchuan-verify-{}-{id}.pcm", std::process::id()));
        match options.open(&path) {
            Ok(file) => {
                #[cfg(not(windows))]
                std::fs::remove_file(&path)?;
                return Ok(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn invalid_file() -> AsrError {
    AsrError::new("invalid_audio", "无法解码音频，请提供有效的 WAV 或 FLAC。")
}

fn scratch_error() -> AsrError {
    AsrError::new("storage_failed", "无法写入回放临时音频。")
}
