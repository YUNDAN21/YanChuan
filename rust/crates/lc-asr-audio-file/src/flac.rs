use std::io;

use claxon::{Block, FlacReader, FlacReaderOptions};
use lc_asr_core::ReadSeek;
use lc_asr_dsp::mean_f32;

use crate::{StreamInfo, invalid_data};

pub(crate) struct Flac<'a> {
    reader: FlacReader<Box<dyn ReadSeek + 'a>>,
    block: Block,
    position: u32,
    channels: u32,
    scale: f64,
}

impl<'a> Flac<'a> {
    pub(crate) fn open(reader: Box<dyn ReadSeek + 'a>) -> io::Result<(Self, StreamInfo)> {
        let reader = FlacReader::new_ext(
            reader,
            FlacReaderOptions {
                read_vorbis_comment: false,
                metadata_only: false,
            },
        )
        .map_err(|_| invalid_data())?;
        let info = reader.streaminfo();
        let scale = 1.0 / (1_u64 << (info.bits_per_sample - 1)) as f64;
        Ok((
            Self {
                reader,
                block: Block::empty(),
                position: 0,
                channels: info.channels,
                scale,
            },
            StreamInfo {
                rate: info.sample_rate,
                channels: info.channels as usize,
                frames: info.samples,
            },
        ))
    }

    pub(crate) fn append(&mut self, output: &mut Vec<f32>, count: usize) -> io::Result<()> {
        let mut blocks = self.reader.blocks();
        output.reserve(count - output.len());
        while output.len() < count {
            if self.position == self.block.duration() {
                let buffer = std::mem::replace(&mut self.block, Block::empty()).into_buffer();
                self.block = blocks
                    .read_next_or_eof(buffer)
                    .map_err(|_| invalid_data())?
                    .ok_or_else(invalid_data)?;
                if self.block.channels() != self.channels || self.block.duration() == 0 {
                    return Err(invalid_data());
                }
                self.position = 0;
            }
            let available = (self.block.duration() - self.position) as usize;
            let end = self.position + available.min(count - output.len()) as u32;
            let mut channels = [0.0; 8];
            let channels = &mut channels[..self.channels as usize];
            for index in self.position..end {
                for (channel, sample) in channels.iter_mut().enumerate() {
                    *sample =
                        (f64::from(self.block.sample(channel as u32, index)) * self.scale) as f32;
                }
                output.push(mean_f32(channels));
            }
            self.position = end;
        }
        Ok(())
    }
}
