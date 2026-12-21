use std::io;

use lc_capture::{CallbackControl, InputEvent};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, WAVE_FORMAT_PCM,
    WAVEFORMATEX,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::core::GUID;

pub(crate) const CALLBACK_FRAMES: usize = 1024;
const INPUT_OVERFLOW: u32 = 0x0000_0002;

pub(crate) struct PacketFlags(pub(crate) u32);

impl PacketFlags {
    pub(crate) fn silent(&self) -> bool {
        self.0 & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0
    }

    pub(crate) fn callback_flags(&self) -> u32 {
        if self.0 & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
            INPUT_OVERFLOW
        } else {
            0
        }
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
