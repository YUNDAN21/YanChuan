use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use crate::deletion::{path_error, reject_link, resolve};
use crate::store::{db_error, read_database};
use crate::{MeetingError, Result};

pub const OPUS_FILENAME: &str = "recording.opus";
pub const RECORDING_FILENAME: &str = "recording.wav";
pub const RATE: u32 = 16_000;

const HEADER_LEN: usize = 44;
const WRITE_ERROR: &str =
    "原始录音写入失败，转写继续；已写出的部分保留，请检查磁盘空间和目录权限。";

pub type RecordingErrorObserver = dyn Fn(&str) + Send + Sync;
pub type RecordingAvailableObserver = dyn Fn() + Send + Sync;

pub struct MeetingRecording {
    path: PathBuf,
    inner: Mutex<RecordingState>,
    on_error: Arc<RecordingErrorObserver>,
    on_available: Option<Arc<RecordingAvailableObserver>>,
}

#[derive(Default)]
struct RecordingState {
    owner: Option<File>,
    file: Option<File>,
    frames: u64,
    channels: u16,
    closed: bool,
    failed: bool,
    announced: bool,
}

impl MeetingRecording {
    pub fn new(
        directory: &Path,
        on_error: Arc<RecordingErrorObserver>,
        on_available: Option<Arc<RecordingAvailableObserver>>,
    ) -> Self {
        Self {
            path: directory.join(RECORDING_FILENAME),
            inner: Mutex::new(RecordingState::default()),
            on_error,
            on_available,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Only the session that successfully created and finalized this file
    /// may replace it with a compressed copy.
    pub fn complete_stereo(&self) -> bool {
        let state = self.inner.lock();
        state.closed && !state.failed && state.channels == 2 && state.frames > 0
    }

    pub fn frames(&self) -> u64 {
        self.inner.lock().frames
    }

    /// Release the recording's internal locks before invoking either observer.
    pub fn append_pcm(&self, pcm: &[u8]) {
        self.append(pcm, 1)
    }
    /// Interleaved signed PCM16. Left is the microphone, right is system audio.
    pub fn append_stereo(&self, pcm: &[u8]) {
        self.append(pcm, 2)
    }
    fn append(&self, pcm: &[u8], channels: u16) {
        let available = {
            let mut inner = self.inner.lock();
            if inner.closed || inner.failed {
                return;
            }
            match self.write_pcm_locked(&mut inner, pcm, channels) {
                Ok(()) => Some(!std::mem::replace(&mut inner.announced, true)),
                Err(_) => {
                    inner.failed = true;
                    inner.file.take();
                    inner.owner.take();
                    None
                }
            }
        };
        match available {
            Some(true) => {
                if let Some(observer) = &self.on_available {
                    observer();
                }
            }
            Some(false) => {}
            None => (self.on_error)(WRITE_ERROR),
        }
    }

    fn write_pcm_locked(
        &self,
        inner: &mut RecordingState,
        pcm: &[u8],
        channels: u16,
    ) -> io::Result<()> {
        let stride = u64::from(channels) * 2;
        if pcm.len() as u64 % stride != 0 || (inner.channels != 0 && inner.channels != channels) {
            return Err(io::Error::other("录音声道或帧长度不一致"));
        }
        inner.channels = channels;
        if inner.file.is_none() {
            inner.owner = Some(
                crate::ownership::try_acquire(&self.path.with_file_name(".lc-recording.lock"))
                    .map_err(|_| io::Error::other("录音锁不可用"))?
                    .ok_or_else(|| io::Error::other("录音正在使用"))?,
            );
            let mut file = File::create_new(&self.path)?;
            file.write_all(&wav_header(0, channels)?)?;
            inner.file = Some(file);
        }
        let file = inner.file.as_mut().expect("recording created");
        wav_header(inner.frames * stride + pcm.len() as u64, channels)?;
        file.seek(SeekFrom::End(0))?;
        if file.write(pcm)? != pcm.len() {
            return Err(io::Error::other("录音写入不完整"));
        }
        inner.frames += pcm.len() as u64 / stride;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&wav_header(inner.frames * stride, channels)?)
    }

    /// Release the recording's internal locks before invoking either observer.
    pub fn finish(&self) {
        let failed = {
            let mut inner = self.inner.lock();
            if inner.closed {
                return;
            }
            inner.closed = true;
            let _owner = inner.owner.take();
            let failed = inner
                .file
                .take()
                .is_some_and(|file| close_recording(file).is_err());
            inner.failed |= failed;
            failed
        };
        if failed {
            (self.on_error)(WRITE_ERROR);
        }
    }
}

#[cfg(windows)]
fn close_recording(file: File) -> io::Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;

    // SAFETY: File transfers unique ownership of the open handle to this call.
    if unsafe { CloseHandle(file.into_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn close_recording(mut file: File) -> io::Result<()> {
    file.flush()
}

pub fn wav_header(size: u64, channels: u16) -> io::Result<[u8; HEADER_LEN]> {
    if !matches!(channels, 1 | 2) {
        return Err(io::Error::other("不支持的录音声道数"));
    }
    let size = u32::try_from(size)
        .ok()
        .filter(|size| *size <= u32::MAX - 36)
        .ok_or_else(|| io::Error::other("录音超过 WAV 文件的 4 GiB 上限"))?;
    let mut header =
        *b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\x02\0\x10\0data\0\0\0\0";
    header[4..8].copy_from_slice(&(size + 36).to_le_bytes());
    header[22..24].copy_from_slice(&channels.to_le_bytes());
    header[32..34].copy_from_slice(&(channels * 2).to_le_bytes());
    header[24..28].copy_from_slice(&RATE.to_le_bytes());
    header[28..32].copy_from_slice(&(RATE * 2 * u32::from(channels)).to_le_bytes());
    header[40..44].copy_from_slice(&size.to_le_bytes());
    Ok(header)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingFile {
    #[serde(serialize_with = "crate::path::serialize")]
    pub path: PathBuf,
    pub started_at: String,
    pub bytes: u64,
}

pub fn recording_path(directory: &Path) -> Result<Option<PathBuf>> {
    let path = directory.join(RECORDING_FILENAME);
    reject_link(&path)?;
    if path.is_file() {
        return Ok(Some(path));
    }
    let path = directory.join(OPUS_FILENAME);
    reject_link(&path)?;
    Ok(path.is_file().then_some(path))
}

/// Only the fixed PCM layout written by MeetingRecording uses our device order.
pub fn stereo_recording(file: &mut File) -> io::Result<bool> {
    let mut header = [0; HEADER_LEN];
    file.rewind()?;
    let read = file.read_exact(&mut header);
    file.rewind()?;
    if read.is_err() {
        return Ok(false);
    }
    let expected = wav_header(0, 2)?;
    Ok(header[..4] == expected[..4] && header[8..40] == expected[8..40])
}

pub fn repair_recording(directory: &Path) -> Result<()> {
    let Some(path) = recording_path(directory)? else {
        return Ok(());
    };
    if path.file_name().is_some_and(|n| n == OPUS_FILENAME) {
        return Ok(());
    }
    let Some(_owner) = crate::ownership::try_acquire(&directory.join(".lc-recording.lock"))? else {
        return Ok(());
    };
    let mut stream = File::open(&path).map_err(path_error)?;
    let mut header = [0; HEADER_LEN];
    let invalid_header = || MeetingError::request_failed("录音 WAV 文件头无效");
    if let Err(error) = stream.read_exact(&mut header) {
        return Err(if error.kind() == io::ErrorKind::UnexpectedEof {
            invalid_header()
        } else {
            path_error(error)
        });
    }
    let channels = u16::from_le_bytes([header[22], header[23]]);
    let valid_header = wav_header(0, channels).map_err(|_| invalid_header())?;
    if header[..4] != valid_header[..4] || header[8..40] != valid_header[8..40] {
        return Err(invalid_header());
    }
    let physical_size = stream.metadata().map_err(path_error)?.len();
    let stride = 2 * u64::from(channels);
    let size = physical_size.saturating_sub(HEADER_LEN as u64) / stride * stride;
    let repaired = wav_header(size, channels).map_err(path_error)?;
    if header == repaired && physical_size == HEADER_LEN as u64 + size {
        return Ok(());
    }
    drop(stream);
    let mut stream = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(path_error)?;
    stream.write_all(&repaired).map_err(path_error)?;
    stream.set_len(HEADER_LEN as u64 + size).map_err(path_error)
}

pub fn validate_retention(mode: &str, count: i64) -> Result<()> {
    if !matches!(mode, "none" | "recent" | "all") {
        return Err(MeetingError::request_failed("不支持的录音保留方式"));
    }
    if !(1..=999).contains(&count) {
        return Err(MeetingError::request_failed(
            "录音保留数量须为 1–999 的整数",
        ));
    }
    Ok(())
}

pub fn recording_files(root: &Path) -> Result<Vec<RecordingFile>> {
    let root = resolve(root).map_err(path_error)?;
    let children = match fs::read_dir(root) {
        Ok(children) => children,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(path_error(error)),
    };
    let mut files = Vec::new();
    for entry in children {
        let directory = entry.map_err(path_error)?.path();
        reject_link(&directory)?;
        if !directory.is_dir() {
            continue;
        }
        let Some(path) = recording_path(&directory)? else {
            continue;
        };
        let database = directory.join("meeting.sqlite3");
        if !database.is_file() {
            continue;
        }
        reject_link(&database)?;
        let db = read_database(&directory)?;
        let started_at = db
            .query_row("SELECT started_at FROM meeting", [], |row| row.get(0))
            .optional()
            .map_err(db_error)?;
        if let Some(started_at) = started_at {
            let bytes = path.metadata().map_err(path_error)?.len();
            files.push(RecordingFile {
                path,
                started_at,
                bytes,
            });
        }
    }
    files.sort_by(|left, right| {
        (&right.started_at, crate::path::path_to_string(&right.path))
            .cmp(&(&left.started_at, crate::path::path_to_string(&left.path)))
    });
    Ok(files)
}

fn resolved_directories(directories: &[PathBuf]) -> Result<Vec<PathBuf>> {
    directories
        .iter()
        .map(|path| resolve(path).map_err(path_error))
        .collect()
}

pub fn plan_recording_retention(
    root: &Path,
    mode: &str,
    count: i64,
    active_directories: &[PathBuf],
) -> Result<Vec<RecordingFile>> {
    validate_retention(mode, count)?;
    let files = recording_files(root)?;
    if mode == "all" {
        return Ok(Vec::new());
    }
    let active = resolved_directories(active_directories)?;
    let skip = if mode == "recent" { count as usize } else { 0 };
    Ok(files
        .into_iter()
        .skip(skip)
        .filter(|item| {
            crate::ownership::try_acquire(&item.path.with_file_name(".lc-recording.lock"))
                .is_ok_and(|v| v.is_some())
        })
        .filter(|file| {
            file.path
                .parent()
                .is_none_or(|parent| !active.iter().any(|path| path == parent))
        })
        .collect())
}

pub fn apply_recording_retention(
    root: &Path,
    mode: &str,
    count: i64,
    active_directories: &[PathBuf],
    confirmed_plan: Option<&[RecordingFile]>,
) -> Result<Vec<RecordingFile>> {
    validate_retention(mode, count)?;
    let plan = match confirmed_plan {
        Some(plan) => plan.to_vec(),
        None => plan_recording_retention(root, mode, count, active_directories)?,
    };
    let root = resolve(root).map_err(path_error)?;
    let active = resolved_directories(active_directories)?;
    let mut owners = Vec::new();
    let outside = || MeetingError::request_failed("只能清理会议目录内的固定录音文件");
    for item in &plan {
        let parent = item.path.parent().ok_or_else(outside)?;
        reject_link(parent)?;
        reject_link(&item.path)?;
        let parent = resolve(parent).map_err(path_error)?;
        if item
            .path
            .file_name()
            .is_none_or(|name| name != RECORDING_FILENAME && name != OPUS_FILENAME)
            || parent.parent() != Some(root.as_path())
        {
            return Err(outside());
        }
        owners.push(
            crate::ownership::try_acquire(&parent.join(".lc-recording.lock"))?
                .ok_or_else(|| MeetingError::request_failed("正在录音的会议不能清理"))?,
        );
        if item.path.metadata().map_err(path_error)?.len() != item.bytes {
            return Err(MeetingError::request_failed("录音已变化，请重新确认"));
        }
        if active.contains(&parent) {
            return Err(MeetingError::request_failed("正在录音的会议不能清理"));
        }
    }
    for item in &plan {
        fs::remove_file(&item.path).map_err(path_error)?;
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_write_error_is_reported_once_and_keeps_partial_audio() {
        let root =
            std::env::temp_dir().join(format!("lc-meetings-write-error-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let errors = Arc::new(Mutex::new(Vec::new()));
        let reported = errors.clone();
        let writer = MeetingRecording::new(
            &root,
            Arc::new(move |error| reported.lock().push(error.to_owned())),
            None,
        );
        let pcm = [0, 32].repeat(160);
        writer.append_pcm(&pcm);
        // Replace the writer with a real read-only handle after the successful first chunk.
        writer.inner.lock().file = Some(File::open(writer.path()).unwrap());
        writer.append_pcm(&pcm);
        writer.append_pcm(&pcm);
        writer.finish();
        assert_eq!(&*errors.lock(), &[WRITE_ERROR]);
        assert_eq!(writer.frames(), 160);
        repair_recording(&root).unwrap();
        assert_eq!(&fs::read(writer.path()).unwrap()[HEADER_LEN..], pcm);
        fs::remove_dir_all(root).unwrap();
    }
}
