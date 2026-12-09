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

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

pub struct PcmSpool {
    directory: Option<PathBuf>,
    state: Mutex<SpoolState>,
}

#[derive(Default)]
struct SpoolState {
    file: Option<SpoolFile>,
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
        self.file = None;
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
        let pcm = pcm_bytes(samples);
        let mut state = self.state.lock();
        if state.closed {
            return Ok(());
        }
        let write = (|| {
            if state.file.is_none() {
                state.file = Some(match &self.directory {
                    Some(directory) => SpoolFile::create(directory)?,
                    None => SpoolFile::create(&std::env::temp_dir())?,
                });
            }
            let file = &mut state.file.as_mut().unwrap().file;
            file.seek(SeekFrom::End(0))?;
            file.write_all(&pcm)
        })();
        if write.is_err() {
            state.disable();
        } else {
            state.frames += samples.len() as u64;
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
        if state.file.is_none() || begin < 0 || finish < begin || finish as u64 > state.frames {
            return Err(AsrError::new("capture_backlog", "临时音频中没有这段录音。"));
        }
        let file = &mut state.file.as_mut().unwrap().file;
        let byte_count = (finish - begin) as u64 * 2;
        let mut data = Vec::with_capacity(byte_count as usize);
        let read = file
            .seek(SeekFrom::Start(begin as u64 * 2))
            .and_then(|_| file.take(byte_count).read_to_end(&mut data));
        if read.is_err() || data.len() % 2 != 0 {
            state.disable();
            return Err(AsrError::new("capture_backlog", "临时音频读取失败。"));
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
        if let Some(file) = &mut state.file
            && file.file.flush().is_err()
        {
            state.disable();
        }
        Ok(())
    }
}

impl Backlog for PcmSpool {
    fn close(&self) -> io::Result<()> {
        PcmSpool::close(self);
        Ok(())
    }
}
