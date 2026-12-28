use std::io;

use lc_capture::{CallbackControl, ContinuityEvent, InputEvent};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, WAVE_FORMAT_PCM, WAVEFORMATEX,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::core::GUID;

pub(crate) const CALLBACK_FRAMES: usize = 1024;

pub(crate) struct PacketFlags(pub(crate) u32);

impl PacketFlags {
    pub(crate) fn silent(&self) -> bool {
        self.0 & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0
    }
}

pub(crate) struct PacketInfo {
    pub(crate) flags: PacketFlags,
    pub(crate) frames: u32,
    pub(crate) position: u64,
    pub(crate) qpc_100ns: u64,
}

/// Per driver start. Observe before batching so multiple gaps in a single
/// 1024-frame callback survive, including a short final packet.
#[derive(Default)]
pub(crate) struct PacketTracker {
    seen: bool,
    previous: Option<(u64, u64)>,
}

impl PacketTracker {
    pub(crate) fn observe(&mut self, info: PacketInfo, rate: u32) -> Option<ContinuityEvent> {
        let PacketInfo {
            flags: PacketFlags(flags),
            frames,
            position,
            qpc_100ns,
        } = info;
        if frames == 0 {
            return None;
        }
        let first = !std::mem::replace(&mut self.seen, true);
        let discontinuity = AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32;
        let marked = flags & discontinuity != 0;
        let other = flags & !(discontinuity | AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
        let previous = self.previous.take();
        let next = position.checked_add(u64::from(frames));
        let bad_time = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0
            || previous.is_some_and(|(_, time)| qpc_100ns < time)
            || next.is_none();
        if bad_time || other != 0 {
            // Neither this packet nor its neighbor can bound a reliable gap.
            return Some(ContinuityEvent::Anomaly {
                missing_frames: None,
                timestamp_error: bad_time,
            });
        }
        self.previous = next.map(|end| (end, qpc_100ns));
        if first && marked {
            return Some(ContinuityEvent::StartDiscontinuity);
        }
        if let Some((expected, prior_time)) = previous {
            if position < expected {
                // Discard a regressing position rather than counting the
                // subsequent return to the old timeline as lost samples.
                self.previous = None;
                return Some(ContinuityEvent::Anomaly {
                    missing_frames: None,
                    timestamp_error: true,
                });
            }
            if position > expected {
                let missing = position - expected;
                // A device counter jump much larger than wall time is a
                // clock fault. Allow one second of scheduling tolerance.
                let elapsed = qpc_100ns - prior_time;
                let plausible = rate > 0
                    && u128::from(missing) * 10_000_000
                        <= (u128::from(elapsed) + 10_000_000) * u128::from(rate);
                if !plausible {
                    self.previous = None;
                }
                return Some(ContinuityEvent::Anomaly {
                    missing_frames: plausible.then_some(missing),
                    timestamp_error: !plausible,
                });
            }
        }
        marked.then_some(ContinuityEvent::Anomaly {
            missing_frames: None,
            timestamp_error: false,
        })
    }
}

enum Encoding {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Encoding {
    fn bytes(&self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn sample(&self, bytes: &[u8]) -> f32 {
        match self {
            Self::U8 => (f32::from(bytes[0]) - 128.0) / 128.0,
            Self::I16 => f32::from(i16::from_le_bytes(bytes.try_into().unwrap())) / 32768.0,
            Self::I24 => {
                i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) as f32 / 2147483648.0
            }
            Self::I32 => i32::from_le_bytes(bytes.try_into().unwrap()) as f32 / 2147483648.0,
            Self::F32 => f32::from_le_bytes(bytes.try_into().unwrap()),
            Self::F64 => f64::from_le_bytes(bytes.try_into().unwrap()) as f32,
        }
    }
}

pub(crate) struct PacketFormat {
    encoding: Encoding,
    frame_bytes: usize,
    output_channels: u16,
}

impl PacketFormat {
    pub(crate) fn new(
        format: WAVEFORMATEX,
        subtype: Option<GUID>,
        output_channels: u16,
    ) -> io::Result<Self> {
        let unsupported =
            || io::Error::new(io::ErrorKind::Unsupported, "不支持设备的 WASAPI 混音格式。");
        let kind = match (u32::from(format.wFormatTag), subtype) {
            (WAVE_FORMAT_PCM, _) | (WAVE_FORMAT_EXTENSIBLE, Some(KSDATAFORMAT_SUBTYPE_PCM)) => {
                WAVE_FORMAT_PCM
            }
            (WAVE_FORMAT_IEEE_FLOAT, _)
            | (WAVE_FORMAT_EXTENSIBLE, Some(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT)) => {
                WAVE_FORMAT_IEEE_FLOAT
            }
            _ => return Err(unsupported()),
        };
        let encoding = match (kind, format.wBitsPerSample) {
            (WAVE_FORMAT_PCM, 8) => Encoding::U8,
            (WAVE_FORMAT_PCM, 16) => Encoding::I16,
            (WAVE_FORMAT_PCM, 24) => Encoding::I24,
            (WAVE_FORMAT_PCM, 32) => Encoding::I32,
            (WAVE_FORMAT_IEEE_FLOAT, 32) => Encoding::F32,
            (WAVE_FORMAT_IEEE_FLOAT, 64) => Encoding::F64,
            _ => return Err(unsupported()),
        };
        let frame_bytes = usize::from(format.nBlockAlign);
        if output_channels == 0
            || output_channels > format.nChannels
            || frame_bytes != encoding.bytes() * usize::from(format.nChannels)
        {
            return Err(unsupported());
        }
        // Extensible PCM stores valid bits at the most significant end of the container.
        Ok(Self {
            encoding,
            frame_bytes,
            output_channels,
        })
    }

    pub(crate) fn packet_bytes(&self, frames: usize) -> Option<usize> {
        frames
            .checked_mul(self.frame_bytes)
            .filter(|&size| size <= isize::MAX as usize)
    }

    /// A silent packet supplies no readable bytes. The PCM still covers its full frame count.
    pub(crate) fn decode(&self, bytes: Option<&[u8]>, frames: usize, output: &mut Vec<f32>) {
        output.clear();
        let channels = usize::from(self.output_channels);
        if let Some(bytes) = bytes {
            let width = self.encoding.bytes();
            output.reserve(frames * channels);
            for frame in bytes.chunks_exact(self.frame_bytes) {
                for sample in frame.chunks_exact(width).take(channels) {
                    output.push(self.encoding.sample(sample));
                }
            }
        } else {
            output.resize(frames * channels, 0.0);
        }
    }
}

pub(crate) struct CallbackBuffer {
    channels: u16,
    samples: Vec<f32>,
    flags: u32,
}

impl CallbackBuffer {
    pub(crate) fn new(channels: u16) -> Self {
        Self {
            channels,
            samples: Vec::with_capacity(CALLBACK_FRAMES * usize::from(channels)),
            flags: 0,
        }
    }

    fn clear(&mut self) {
        self.samples.clear();
        self.flags = 0;
    }

    pub(crate) fn flush(
        &mut self,
        callback: impl FnOnce(InputEvent<'_>) -> io::Result<CallbackControl>,
    ) -> io::Result<()> {
        if !self.samples.is_empty() {
            let result = callback(InputEvent::Pcm {
                interleaved: &self.samples,
                frames: self.samples.len() / usize::from(self.channels),
                channels: self.channels,
                flags: self.flags | lc_capture::INPUT_TAIL,
            });
            self.clear();
            result?;
        }
        Ok(())
    }

    pub(crate) fn push(
        &mut self,
        mut samples: &[f32],
        flags: u32,
        mut callback: impl FnMut(InputEvent<'_>) -> io::Result<CallbackControl>,
    ) -> io::Result<CallbackControl> {
        let block_len = CALLBACK_FRAMES * usize::from(self.channels);
        self.flags |= flags;
        while !samples.is_empty() {
            let count = samples.len().min(block_len - self.samples.len());
            let (head, remaining) = samples.split_at(count);
            self.samples.extend_from_slice(head);
            samples = remaining;
            if self.samples.len() == block_len {
                let result = callback(InputEvent::Pcm {
                    interleaved: &self.samples,
                    frames: CALLBACK_FRAMES,
                    channels: self.channels,
                    flags: self.flags,
                });
                self.clear();
                if result? == CallbackControl::Stop {
                    return Ok(CallbackControl::Stop);
                }
            }
        }
        Ok(CallbackControl::Continue)
    }
}

#[cfg(test)]
mod tests;
