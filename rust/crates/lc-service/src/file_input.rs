use crate::media::{self, Format};
use crate::{Result, ServiceError, StartSession};
use lc_asr_pipeline::FileCursor;
use lc_meetings::MeetingStore;
use std::{
    fs::{File, OpenOptions},
    path::Path,
};

pub(crate) struct FileInput {
    pub audio: File,
    pub cursor: FileCursor,
    pub descriptor: Option<String>,
    // Ownership spans preparation, every commit and terminal status, including panic cleanup.
    _writer: File,
}

pub(crate) fn writer(store: &MeetingStore) -> Result<File> {
    let path = store.directory().join("file.writer");
    if path.is_symlink() {
        return Err(ServiceError::request_failed("会议锁路径异常"));
    }
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).write(true).read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut opts, 3);
    let file = opts
        .open(path)
        .map_err(|_| ServiceError::request_failed("无法取得会议写入权限"))?;
    file.try_lock()
        .map_err(|_| ServiceError::request_failed("该文件会议正在其他进程中转写，请稍后再试"))?;
    Ok(file)
}

// Only stored in meeting.sqlite3. No descriptor or path goes over IPC or into exports.
#[derive(serde::Serialize, serde::Deserialize)]
struct Source {
    identity: String,
    change_time: i64,
    path: std::path::PathBuf,
    duration_bits: Option<u64>,
    #[serde(default)]
    demuxer: Option<String>,
    #[serde(default)]
    decoder: Option<String>,
    language: String,
}

#[cfg(windows)]
pub(crate) fn identity(file: &File) -> Option<(String, i64)> {
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_ID_INFO, FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: live handle and writable FILE_ID_INFO with the exact requested size.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
        || info.FileId.Identifier == [0; 16]
        || info.VolumeSerialNumber == 0
    {
        return None;
    }
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: same live handle, this time with the FileBasicInfo output type.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of_val(&basic) as u32,
        )
    } == 0
        || basic.ChangeTime == 0
    {
        return None;
    }
    let m = file.metadata().ok()?;
    if m.creation_time() == 0 || m.last_write_time() == 0 {
        return None;
    }
    Some((
        format!(
            "win1/{}/{:?}/{}/{}/{}",
            info.VolumeSerialNumber,
            info.FileId.Identifier,
            m.creation_time(),
            m.last_write_time(),
            m.file_size()
        ),
        basic.ChangeTime,
    ))
}

#[cfg(not(windows))]
pub(crate) fn identity(_: &File) -> Option<(String, i64)> {
    None
}

impl FileInput {
    pub(crate) fn voice_source_id(saved: &str) -> Result<String> {
        let source: Source = serde_json::from_str(saved)
            .map_err(|_| ServiceError::request_failed("无法读取原文件信息。"))?;
        Ok(source.identity)
    }
    pub(crate) fn for_voices(
        saved: &str,
        stop: &dyn lc_asr_core::Cancellation,
    ) -> Result<(File, (String, i64))> {
        let mismatch = || ServiceError::request_failed("原文件或解码方式已改变，不能重新分析。");
        let s: Source = serde_json::from_str(saved).map_err(|_| mismatch())?;
        let f = Self::open(&s.path)?;
        // A demuxed temporary file gets a fresh identity each time.
        let original = identity(&f).ok_or_else(mismatch)?;
        if original != (s.identity, s.change_time) {
            return Err(mismatch());
        }
        let mut audio = if s.demuxer.is_some() {
            let decoded = media::decode(&s.path, &f, s.decoder.as_deref(), stop)?;
            if s.decoder.as_deref() != Some(decoded.decoder) {
                return Err(mismatch());
            }
            decoded.file
        } else {
            f
        };
        let duration = lc_asr_audio_file::AudioDecoder::default()
            .duration_seconds(lc_asr_core::AudioSource::Reader(&mut audio))?;
        if Some(duration.to_bits()) != s.duration_bits {
            return Err(mismatch());
        }
        std::io::Seek::rewind(&mut audio).map_err(|_| mismatch())?;
        Ok((audio, original))
    }

    /// Reopen only the unchanged original identified at import. The path stays
    /// inside the service, and playback never needs to decode the whole file.
    pub(crate) fn for_playback(saved: &str) -> Result<(File, &'static str)> {
        let invalid = || ServiceError::request_failed("导入的原文件已更改或无法播放。");
        let s: Source = serde_json::from_str(saved).map_err(|_| invalid())?;
        let mime = match s
            .path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "wav" => "audio/wav",
            "flac" => "audio/flac",
            "mp3" => "audio/mpeg",
            "m4a" | "m4b" | "mp4" | "mov" => "audio/mp4",
            "aac" => "audio/aac",
            "oga" | "ogg" | "opus" => "audio/ogg",
            "webm" => "audio/webm",
            _ => return Err(invalid()),
        };
        let file = Self::open(&s.path)?;
        if identity(&file) != Some((s.identity, s.change_time)) {
            return Err(invalid());
        }
        Ok((file, mime))
    }

    pub fn open(path: &Path) -> Result<File> {
        let mut opts = OpenOptions::new();
        opts.read(true);
        // Deny writes and replacement until the task and decoder have both stopped.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut opts, 1);
        opts.open(path).map_err(|_| {
            ServiceError::request_failed("原文件不存在或被占用，请重新选择未改动的原文件")
        })
    }

    pub fn prepare(
        mut audio: File,
        store: &MeetingStore,
        request: &mut StartSession,
    ) -> Result<Self> {
        let writer = writer(store)?;
        let path = request.file.as_ref().expect("file task");
        let demuxer = match media::format(path) {
            Some(Format::Media { demuxer, .. }) => Some(demuxer.to_owned()),
            _ => None,
        };
        // Compressed duration is only known after conversion, outside the command lock.
        let duration = if demuxer.is_none() {
            lc_asr_audio_file::AudioDecoder::default()
                .duration_seconds(lc_asr_core::AudioSource::Reader(&mut audio))
                .ok()
        } else {
            None
        };
        let mut descriptor = identity(&audio)
            .filter(|_| duration.is_some() || demuxer.is_some())
            .map(|(identity, change_time)| Source {
                identity,
                change_time,
                demuxer,
                decoder: None,
                duration_bits: duration.map(f64::to_bits),
                path: path.clone(),
                language: request.selection.language.clone(),
            });
        let mut cursor = FileCursor::default();
        if let Some(resume) = &request.resume {
            let (saved, end, total) = store.file_cursor(resume.committed_chunks)?;
            let mismatch = || {
                ServiceError::request_failed(
                    "无法确认是未改动的原文件。请选择原文件，或从头导入为新会议。",
                )
            };
            let previous: Source = serde_json::from_str(&saved).map_err(|_| mismatch())?;
            let current = descriptor.as_mut().ok_or_else(mismatch)?;
            if current.demuxer.is_some() {
                current.duration_bits = previous.duration_bits;
                current.decoder.clone_from(&previous.decoder);
                if current.decoder.is_some() != total.is_some() {
                    return Err(mismatch());
                }
            }
            // A rename changes NTFS ChangeTime. Still require explicit reselection
            // and the same volume, file ID, creation/write times, length and duration.
            if current.identity != previous.identity
                || current.demuxer != previous.demuxer
                || current.duration_bits != previous.duration_bits
                || current
                    .duration_bits
                    .map(|bits| (f64::from_bits(bits) * 1000.).round() as i64)
                    != total
                || current.path == previous.path && current.change_time != previous.change_time
                || !matches!(previous.language.as_str(), "auto" | "zh" | "ja" | "en")
            {
                return Err(mismatch());
            }
            request.selection.language = previous.language;
            cursor = FileCursor {
                chunks: resume.committed_chunks as u64,
                end_seconds: end,
            };
        }
        let descriptor = descriptor
            .map(|mut source| {
                source.language = request.selection.language.clone();
                serde_json::to_string(&source)
                    .map_err(|_| ServiceError::request_failed("无法保存文件断点"))
            })
            .transpose()?;
        if request.resume.is_none() {
            let ms = duration.map(|seconds| (seconds * 1000.).round() as i64);
            if let Some(saved) = &descriptor {
                store.bind_file(saved, ms)?;
            } else if let Some(ms) = ms {
                store.set_file_duration(ms)?;
            }
        }
        Ok(Self {
            audio,
            cursor,
            descriptor,
            _writer: writer,
        })
    }

    pub fn decoded_audio(
        &self,
        path: &Path,
        store: &MeetingStore,
        stop: &dyn lc_asr_core::Cancellation,
    ) -> Result<File> {
        let mismatch = || {
            ServiceError::request_failed(
                "解码方式或音频时长与断点不符，已保留历史。请恢复原解码环境，或从头导入为新会议。",
            )
        };
        let mut source: Option<Source> = self
            .descriptor
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| mismatch())?;
        let mut decoded = media::decode(
            path,
            &self.audio,
            source.as_ref().and_then(|s| s.decoder.as_deref()),
            stop,
        )?;
        let duration = lc_asr_audio_file::AudioDecoder::default()
            .duration_seconds(lc_asr_core::AudioSource::Reader(&mut decoded.file))
            .map_err(|_| ServiceError::request_failed("无法读取解码后的音频时长"))?;
        let ms = (duration * 1000.).round() as i64;
        if let (Some(source), Some(saved)) = (&mut source, &self.descriptor) {
            if let Some(bits) = source.duration_bits {
                if bits != duration.to_bits() || source.decoder.as_deref() != Some(decoded.decoder)
                {
                    return Err(mismatch());
                }
            } else {
                source.duration_bits = Some(duration.to_bits());
                source.decoder = Some(decoded.decoder.to_owned());
                let descriptor = serde_json::to_string(source).map_err(|_| mismatch())?;
                store.bind_decoded_file(saved, &descriptor, ms)?;
            }
        } else {
            store.set_file_duration(ms)?;
        }
        Ok(decoded.file)
    }
}

#[cfg(all(windows, test))]
#[test]
fn playback_refuses_a_replaced_import() {
    let root = crate::models::test_support::Scratch::new();
    let path = root.path().join("源录音.WAV");
    std::fs::write(&path, [0u8; 32]).unwrap();
    let (identity, change_time) = identity(&FileInput::open(&path).unwrap()).unwrap();
    let source = Source {
        identity,
        change_time,
        path: path.clone(),
        duration_bits: None,
        demuxer: None,
        decoder: None,
        language: "auto".into(),
    };
    let descriptor = serde_json::to_string(&source).unwrap();
    assert_eq!(FileInput::for_playback(&descriptor).unwrap().1, "audio/wav");
    std::fs::rename(&path, root.path().join("original.wav")).unwrap();
    std::fs::write(&path, [1u8; 32]).unwrap();
    assert!(FileInput::for_playback(&descriptor).is_err());
}
