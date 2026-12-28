use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lc_asr_core::{AsrError, Result, SAMPLE_RATE};
use lc_pycompat::round_half_even_i64;
use parking_lot::Mutex;

use crate::{AudioSink, Backlog};

const PART_FRAMES: u64 = 60 * SAMPLE_RATE as u64;
static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

pub struct PcmSpool {
    directory: Option<PathBuf>,
    state: Mutex<SpoolState>,
}

#[derive(Default)]
struct SpoolState {
    files: VecDeque<SpoolFile>,
    first_part: u64,
    failed: bool,
    frames: u64,
    closed: bool,
}

struct SpoolFile {
    file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

impl SpoolFile {
    fn create(directory: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        options.custom_flags(0x0400_0000); // FILE_FLAG_DELETE_ON_CLOSE
        loop {
            let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!("yanchuan-backlog-{}-{id}.pcm", std::process::id()));
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        file,
                        #[cfg(not(windows))]
                        path,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(not(windows))]
impl Drop for SpoolFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl SpoolState {
    fn disable(&mut self) {
        self.closed = true;
        self.frames = 0;
        self.files.clear();
    }
}

impl Default for PcmSpool {
    fn default() -> Self {
        Self::new(None)
    }
}

impl PcmSpool {
    pub fn new(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            state: Mutex::default(),
        }
    }

    pub fn close(&self) {
        self.state.lock().disable();
    }
}

pub(crate) fn pcm_bytes(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| ((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect()
}

impl AudioSink for PcmSpool {
    fn duration(&self) -> f64 {
        self.state.lock().frames as f64 / f64::from(SAMPLE_RATE)
    }

    fn append(&self, samples: &[f32]) -> io::Result<()> {
        let mut state = self.state.lock();
        if state.closed || state.failed {
            return Ok(());
        }
        let write = (|| -> io::Result<()> {
            let mut remaining = samples;
            while !remaining.is_empty() {
                let offset = state.frames % PART_FRAMES;
                if offset == 0 {
                    let file = match &self.directory {
                        Some(directory) => SpoolFile::create(directory)?,
                        None => SpoolFile::create(&std::env::temp_dir())?,
                    };
                    state.files.push_back(file);
                }
                let count = remaining.len().min((PART_FRAMES - offset) as usize);
                let file = &mut state.files.back_mut().unwrap().file;
                file.seek(SeekFrom::Start(offset * 2))?;
                file.write_all(&pcm_bytes(&remaining[..count]))?;
                state.frames += count as u64;
                remaining = &remaining[count..];
            }
            Ok(())
        })();
        if write.is_err() {
            // The recording receiver must still see this block and all subsequent ones.
            state.failed = true;
        }
        Ok(())
    }

    fn samples(&self, start: f64, end: f64) -> Result<Vec<f32>> {
        if !start.is_finite() || !end.is_finite() {
            return Err(AsrError::new("capture_backlog", "临时音频中没有这段录音。"));
        }
        let begin = round_half_even_i64(start * f64::from(SAMPLE_RATE));
        let finish = round_half_even_i64(end * f64::from(SAMPLE_RATE));
        let mut state = self.state.lock();
        if state.files.is_empty()
            || begin < 0
            || (begin as u64) < state.first_part * PART_FRAMES
            || finish < begin
            || finish as u64 > state.frames
        {
            return Err(AsrError::new("capture_backlog", "临时音频中没有这段录音。"));
        }
        let mut data = vec![0; (finish - begin) as usize * 2];
        let mut position = begin as u64;
        let mut remaining = data.as_mut_slice();
        while !remaining.is_empty() {
            let index = (position / PART_FRAMES - state.first_part) as usize;
            let offset = position % PART_FRAMES;
            let count = remaining.len().min((PART_FRAMES - offset) as usize * 2);
            let file = &mut state.files[index].file;
            if file
                .seek(SeekFrom::Start(offset * 2))
                .and_then(|_| file.read_exact(&mut remaining[..count]))
                .is_err()
            {
                state.failed = true;
                state.disable();
                return Err(AsrError::new("capture_backlog", "临时音频读取失败。"));
            }
            remaining = &mut remaining[count..];
            position += count as u64 / 2;
        }
        Ok(data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32768.0)
            .collect())
    }

    fn finish(&self) -> io::Result<()> {
        let mut state = self.state.lock();
        if let Some(file) = state.files.back_mut()
            && file.file.flush().is_err()
        {
            state.failed = true;
            state.disable();
        }
        Ok(())
    }
}

impl Backlog for PcmSpool {
    fn failed(&self) -> bool {
        self.state.lock().failed
    }

    fn release_before(&self, seconds: f64) {
        let mut state = self.state.lock();
        let through = ((seconds * f64::from(SAMPLE_RATE)) as u64).min(state.frames);
        while (state.first_part + 1) * PART_FRAMES <= through {
            state.files.pop_front();
            state.first_part += 1;
        }
    }

    fn close(&self) -> io::Result<()> {
        PcmSpool::close(self);
        Ok(())
    }
}
