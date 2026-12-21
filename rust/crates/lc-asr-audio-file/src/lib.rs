//! Bounded WAV and FLAC decoding for file recognition.

mod flac;
mod wav;

use std::fs::File;
use std::io::{self, Read, SeekFrom};

use lc_asr_core::{AsrError, AudioChunks, AudioData, FileDecoder, ReadSeek, Result, SAMPLE_RATE};
use lc_asr_dsp::{mean_f32, to_16k};
use lc_pycompat::round_half_even;

pub use lc_asr_core::{AudioChunk, AudioSource};

const QUIET_FRAME: usize = SAMPLE_RATE as usize / 10;

#[derive(Debug, Default, Clone)]
pub struct AudioDecoder {
    pub max_bytes: Option<u64>,
    pub max_seconds: Option<f64>,
}

impl AudioDecoder {
    pub fn new(max_bytes: Option<u64>, max_seconds: Option<f64>) -> Self {
        Self {
            max_bytes,
            max_seconds,
        }
    }

    /// Read the declared duration using the same header checks as decoding.
    pub fn duration_seconds(&self, source: AudioSource<'_>) -> Result<f64> {
        let windows = self.open(source, 1.0)?;
        Ok(windows.frames as f64 / f64::from(windows.rate))
    }

    /// Lazily read and resample one window at a time. Borrowed sources stay open.
    pub fn chunks<'a>(&'a self, source: AudioSource<'a>, chunk_seconds: f64) -> AudioChunks<'a> {
        let mut source = Some(source);
        let mut windows = None;
        Box::new(std::iter::from_fn(move || {
            if let Some(source) = source.take() {
                match self.open(source, chunk_seconds) {
                    Ok(reader) => windows = Some(reader),
                    Err(error) => return Some(Err(error)),
                }
            }
            let result = windows.as_mut()?.next_chunk();
            if !matches!(result, Ok(Some(_))) {
                windows = None;
            }
            result.transpose()
        }))
    }

    fn open<'a>(&self, source: AudioSource<'a>, seconds: f64) -> Result<Windows<'a>> {
        if !seconds.is_finite() || seconds < 0.1 {
            return Err(AsrError::new(
                "invalid_options",
                "文件识别窗口至少需要 0.1 秒。",
            ));
        }
        let (size, mut reader): (_, Box<dyn ReadSeek + 'a>) = match source {
            AudioSource::Path(path) => {
                let size = path.metadata().map_err(|_| invalid_file())?.len();
                self.check_size(size)?;
                (
                    size,
                    Box::new(File::open(path).map_err(|_| invalid_file())?),
                )
            }
            AudioSource::Reader(reader) => {
                let size = reader.seek(SeekFrom::End(0)).map_err(|_| invalid_file())?;
                reader.rewind().map_err(|_| invalid_file())?;
                self.check_size(size)?;
                (size, Box::new(reader))
            }
        };

        let mut header = [0; 12];
        reader.read_exact(&mut header).map_err(|_| invalid_file())?;
        reader.rewind().map_err(|_| invalid_file())?;
        let (reader, info) = match (&header[..4], &header[8..]) {
            (b"fLaC", _) => {
                let (reader, info) = flac::Flac::open(reader).map_err(|_| invalid_file())?;
                (Reader::Flac(reader), info)
            }
            (b"RIFF" | b"RIFX" | b"RF64", b"WAVE") => {
                let (reader, info) = wav::Wav::open(reader, size).map_err(|_| invalid_file())?;
                (Reader::Wav(reader), info)
            }
            (b"FORM", b"AIFF" | b"AIFC") | (b"OggS" | b".snd" | b"riff" | b"caff", _) => {
                return Err(AsrError::new("unsupported_audio", "目前支持 WAV 和 FLAC。"));
            }
            _ => return Err(invalid_file()),
        };
        if !(8000..=192_000).contains(&info.rate) || !(1..=8).contains(&info.channels) {
            return Err(AsrError::new("invalid_audio", "采样率或声道数量不受支持。"));
        }
        let duration = info.frames.unwrap_or(i64::MAX as u64) as f64 / f64::from(info.rate);
        if duration < 0.1 {
            return Err(AsrError::new("audio_too_short", "音频至少需要 0.1 秒。"));
        }
        if self.max_seconds.is_some_and(|limit| duration > limit) {
            return Err(AsrError::new("audio_too_long", "音频时长超过配置上限。"));
        }

        Ok(Windows {
            reader,
            frames: info.frames.ok_or_else(invalid_file)?,
            rate: info.rate,
            window_frames: round_half_even(seconds * f64::from(info.rate)) as u64,
            position: 0,
            pending: Vec::new(),
        })
    }

    fn check_size(&self, size: u64) -> Result<()> {
        if size == 0 {
            return Err(AsrError::new("empty_audio", "音频文件为空。"));
        }
        if self.max_bytes.is_some_and(|limit| size > limit) {
            return Err(AsrError::new(
                "upload_too_large",
                "音频文件超过上传大小限制。",
            ));
        }
        Ok(())
    }
}

impl FileDecoder for AudioDecoder {
    fn chunks<'a>(&'a self, source: AudioSource<'a>, chunk_seconds: f64) -> AudioChunks<'a> {
        AudioDecoder::chunks(self, source, chunk_seconds)
    }
}

struct StreamInfo {
    rate: u32,
    channels: usize,
    frames: Option<u64>,
}

enum Reader<'a> {
    Wav(wav::Wav<'a>),
    Flac(flac::Flac<'a>),
}

struct Windows<'a> {
    reader: Reader<'a>,
    frames: u64,
    rate: u32,
    window_frames: u64,
    position: u64,
    pending: Vec<f32>,
}

impl Windows<'_> {
    fn next_chunk(&mut self) -> Result<Option<AudioChunk>> {
        let remaining = self.frames - self.position;
        if remaining == 0 {
            return Ok(None);
        }
        let mut count = self.window_frames.min(remaining);
        if remaining - count < u64::from(self.rate / 10) {
            count = remaining;
        }
        let count = usize::try_from(count).map_err(|_| invalid_file())?;
        let mut raw = std::mem::take(&mut self.pending);
        match &mut self.reader {
            Reader::Wav(reader) => reader.append(&mut raw, count),
            Reader::Flac(reader) => reader.append(&mut raw, count),
        }
        .map_err(|_| invalid_file())?;
        if raw.iter().any(|sample| !sample.is_finite()) {
            return Err(AsrError::new("invalid_audio", "音频包含非有限数值。"));
        }

        let mut converted = if self.rate == SAMPLE_RATE {
            None
        } else {
            Some(to_16k(&raw, self.rate))
        };
        let samples = converted.as_deref().unwrap_or(&raw);
        let rate = f64::from(self.rate);
        let mut used = count;
        let mut boundary = if count as u64 == remaining {
            "end"
        } else {
            "max_duration"
        };
        if boundary != "end" && samples.len() >= 2 * SAMPLE_RATE as usize {
            let begin = (samples.len() as f64 * 0.8) as usize / QUIET_FRAME;
            let mut squared = [0.0; QUIET_FRAME];
            for index in (begin..samples.len() / QUIET_FRAME).rev() {
                let cut = (index + 1) * QUIET_FRAME;
                for (square, &sample) in squared.iter_mut().zip(&samples[cut - QUIET_FRAME..cut]) {
                    *square = sample * sample;
                }
                if f64::from(mean_f32(&squared).sqrt()) < 0.003 {
                    used = count
                        .min(round_half_even(cut as f64 / f64::from(SAMPLE_RATE) * rate) as usize);
                    boundary = "pause";
                    break;
                }
            }
        }

        // A pause can move the next window back into this read. Keep that raw
        // tail so FLAC can stay streaming and every window is resampled afresh.
        if used < count {
            self.pending = raw.split_off(used);
        }
        let duration = used as f64 / rate;
        if boundary == "pause"
            && let Some(samples) = &mut converted
        {
            samples.truncate(round_half_even(duration * f64::from(SAMPLE_RATE)) as usize);
        }
        let audio = AudioData::from_pcm16k(converted.unwrap_or(raw), Some(duration))?;
        let end = self.position + used as u64;
        let chunk = AudioChunk {
            start: self.position as f64 / rate,
            end: end as f64 / rate,
            audio,
            boundary: boundary.into(),
        };
        self.position = end;
        Ok(Some(chunk))
    }
}

fn invalid_file() -> AsrError {
    AsrError::new("invalid_audio", "无法解码音频，请提供有效的 WAV 或 FLAC。")
}

fn invalid_data() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn read_bytes<const N: usize>(reader: &mut (impl Read + ?Sized)) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}
