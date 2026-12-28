use std::io::{self, SeekFrom};

use lc_asr_core::ReadSeek;
use lc_asr_dsp::mean_f32;

use crate::{StreamInfo, invalid_data, read_bytes};

pub(crate) struct Wav<'a> {
    reader: Box<dyn ReadSeek + 'a>,
    format: Format,
    buffer: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, bytes: &[u8]) -> u16 {
        let bytes = bytes.try_into().unwrap();
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }

    fn u32(self, bytes: &[u8]) -> u32 {
        let bytes = bytes.try_into().unwrap();
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }

    fn u64(self, bytes: &[u8]) -> u64 {
        let bytes = bytes.try_into().unwrap();
        match self {
            Self::Little => u64::from_le_bytes(bytes),
            Self::Big => u64::from_be_bytes(bytes),
        }
    }
}

struct Format {
    endian: Endian,
    rate: u32,
    channels: usize,
    width: usize,
    encoding: Encoding,
}

enum Encoding {
    Pcm,
    Float,
}

impl Format {
    fn parse(bytes: &[u8], endian: Endian) -> io::Result<Self> {
        if bytes.len() < 16 {
            return Err(invalid_data());
        }
        let mut tag = endian.u16(&bytes[..2]);
        let channels = usize::from(endian.u16(&bytes[2..4]));
        let rate = endian.u32(&bytes[4..8]);
        let align = usize::from(endian.u16(&bytes[12..14]));
        let bits = usize::from(endian.u16(&bytes[14..16]));
        if tag == 0xfffe {
            // WAVEFORMATEXTENSIBLE PCM and IEEE float subformat GUIDs.
            if bytes.len() < 40
                || endian.u16(&bytes[16..18]) < 22
                || bytes[26..40] != [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]
            {
                return Err(invalid_data());
            }
            tag = endian.u16(&bytes[24..26]);
        }
        let encoding = match (tag, bits) {
            (1, 8 | 16 | 24 | 32) => Encoding::Pcm,
            (3, 32 | 64) => Encoding::Float,
            _ => return Err(invalid_data()),
        };
        let width = bits / 8;
        if channels != 0 && align != channels * width {
            return Err(invalid_data());
        }
        Ok(Self {
            endian,
            rate,
            channels,
            width,
            encoding,
        })
    }

    fn sample(&self, bytes: &[u8]) -> f32 {
        let endian = self.endian;
        let sample = match (&self.encoding, self.width) {
            (Encoding::Pcm, 1) => (f64::from(bytes[0]) - 128.0) / 128.0,
            (Encoding::Pcm, 2) => f64::from(endian.u16(bytes) as i16) / 32768.0,
            (Encoding::Pcm, 3) => {
                let word = match endian {
                    Endian::Little => i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]),
                    Endian::Big => i32::from_be_bytes([bytes[0], bytes[1], bytes[2], 0]),
                };
                f64::from(word) / 2_147_483_648.0
            }
            (Encoding::Pcm, 4) => f64::from(endian.u32(bytes) as i32) / 2_147_483_648.0,
            (Encoding::Float, 4) => return f32::from_bits(endian.u32(bytes)),
            (Encoding::Float, 8) => f64::from_bits(endian.u64(bytes)),
            _ => unreachable!("validated WAV format"),
        };
        sample as f32
    }
}

impl<'a> Wav<'a> {
    pub(crate) fn open(
        mut reader: Box<dyn ReadSeek + 'a>,
        size: u64,
    ) -> io::Result<(Self, StreamInfo)> {
        let header = read_bytes::<12>(&mut *reader)?;
        let (endian, rf64) = match &header[..4] {
            b"RIFF" => (Endian::Little, false),
            b"RIFX" => (Endian::Big, false),
            b"RF64" => (Endian::Little, true),
            _ => return Err(invalid_data()),
        };

        let mut format = None;
        let mut data_size_64 = None;
        let mut offset = 12;
        while size - offset >= 8 {
            let chunk = read_bytes::<8>(&mut *reader)?;
            let length = u64::from(endian.u32(&chunk[4..]));
            offset += 8;
            match &chunk[..4] {
                b"ds64" if rf64 && length >= 28 => {
                    let lengths = read_bytes::<28>(&mut *reader)?;
                    data_size_64 = Some(endian.u64(&lengths[8..16]));
                }
                b"fmt " => {
                    let mut bytes = [0; 40];
                    let prefix = &mut bytes[..length.min(40) as usize];
                    reader.read_exact(prefix)?;
                    format = Some(Format::parse(prefix, endian)?);
                }
                b"data" => {
                    let format = format.ok_or_else(invalid_data)?;
                    let length = if rf64 && length == u64::from(u32::MAX) {
                        data_size_64.ok_or_else(invalid_data)?
                    } else {
                        length
                    };
                    let frame_bytes = (format.channels * format.width) as u64;
                    let frames = length
                        .min(size - offset)
                        .checked_div(frame_bytes)
                        .unwrap_or(0);
                    let info = StreamInfo {
                        rate: format.rate,
                        channels: format.channels,
                        frames: Some(frames),
                    };
                    return Ok((
                        Self {
                            reader,
                            format,
                            buffer: Vec::new(),
                        },
                        info,
                    ));
                }
                _ => {}
            }
            offset = offset
                .checked_add(length + length % 2)
                .filter(|&next| next <= size)
                .ok_or_else(invalid_data)?;
            reader.seek(SeekFrom::Start(offset))?;
        }
        Err(invalid_data())
    }

    pub(crate) fn append(&mut self, output: &mut Vec<f32>, count: usize) -> io::Result<()> {
        let frame_bytes = self.format.channels * self.format.width;
        let bytes = (count - output.len())
            .checked_mul(frame_bytes)
            .ok_or_else(invalid_data)?;
        self.buffer.resize(bytes, 0);
        self.reader.read_exact(&mut self.buffer)?;
        output.reserve(count - output.len());
        let mut channels = [0.0_f32; 8];
        let channels = &mut channels[..self.format.channels];
        for frame in self.buffer.chunks_exact(frame_bytes) {
            for (sample, bytes) in channels
                .iter_mut()
                .zip(frame.chunks_exact(self.format.width))
            {
                *sample = self.format.sample(bytes);
            }
            output.push(mean_f32(channels));
        }
        Ok(())
    }
}
