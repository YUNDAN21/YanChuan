//! Offline import adapter. The recognizer only sees decoded, seekable audio.
//! Never persist the conversion, and never use a container's estimated length
//! as the EOF checkpoint.
use crate::{Result, ServiceError};
use lc_asr_core::Cancellation;
use std::{
    fs::{File, OpenOptions},
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[cfg(windows)]
mod foundation;

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Direct,
    Media { demuxer: &'static str, system: bool },
}

pub(crate) fn format(path: &Path) -> Option<Format> {
    let (demuxer, system) = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "wav" | "flac" => return Some(Format::Direct),
        "mp3" => ("mp3", true),
        "aac" => ("aac", true),
        "m4a" | "mp4" | "mov" | "m4b" | "3gp" => ("mov", true),
        "wma" => ("asf", true),
        "oga" | "ogg" | "opus" => ("ogg", false),
        "webm" | "mka" | "mkv" => ("matroska", false),
        "amr" => ("amr", false),
        "aiff" | "aif" => ("aiff", false),
        "ape" => ("ape", false),
        _ => return None,
    };
    Some(Format::Media { demuxer, system })
}

fn scratch_error(_: std::io::Error) -> ServiceError {
    ServiceError::request_failed("无法写入临时音频，请检查临时目录的权限和剩余空间。")
}

pub(crate) fn temporary() -> Result<File> {
    let path = std::env::temp_dir().join(format!("yanchuan-import-{}.pcm", uuid::Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.create_new(true).read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        opts.share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let file = opts.open(&path).map_err(scratch_error)?;
    #[cfg(not(windows))]
    std::fs::remove_file(path).map_err(scratch_error)?;
    Ok(file)
}

fn check(stop: &dyn Cancellation) -> Result<()> {
    if stop.is_set() {
        return Err(ServiceError::new("cancelled", "文件解码已停止"));
    }
    Ok(())
}

fn invalid() -> ServiceError {
    ServiceError::new(
        "invalid_audio",
        "无法解码录音。请确认文件完整，包含可读取的音轨且没有加密。",
    )
}

// Both decoders write mono PCM16 at 16 kHz. Reserve a fixed RF64 header
// so long recordings do not wrap a 32-bit WAV length.
const HEADER: u64 = 80;
fn finalize(mut file: File) -> Result<File> {
    let size = file
        .metadata()
        .map_err(scratch_error)?
        .len()
        .checked_sub(HEADER)
        .ok_or_else(invalid)?;
    if size % 2 != 0 || size < 3200 {
        return Err(invalid());
    }
    let mut header = Vec::with_capacity(HEADER as usize);
    header.extend_from_slice(b"RF64\xff\xff\xff\xffWAVEds64\x1c\0\0\0");
    header.extend_from_slice(&(size + HEADER - 8).to_le_bytes());
    header.extend_from_slice(&size.to_le_bytes());
    header.extend_from_slice(&(size / 2).to_le_bytes());
    header.extend_from_slice(b"\0\0\0\0fmt \x10\0\0\0\x01\0\x01\0");
    header.extend_from_slice(&16000u32.to_le_bytes());
    header.extend_from_slice(&32000u32.to_le_bytes());
    header.extend_from_slice(b"\x02\0\x10\0data\xff\xff\xff\xff");
    debug_assert_eq!(header.len(), HEADER as usize);
    file.rewind().map_err(scratch_error)?;
    file.write_all(&header).map_err(scratch_error)?;
    file.rewind().map_err(scratch_error)?;
    Ok(file)
}

pub(crate) fn ffmpeg() -> Option<PathBuf> {
    if let Some(exe) = std::env::var_os("YANCHUAN_FFMPEG") {
        let path = PathBuf::from(exe);
        return (path.is_absolute() && path.is_file()).then_some(path);
    }
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned));
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    sibling
        .into_iter()
        .chain(std::env::split_paths(&dirs))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

fn missing() -> ServiceError {
    ServiceError::new(
        "decoder_missing",
        "此录音需要本机 FFmpeg。请安装 FFmpeg 并加入 PATH 后重启言川，或导入 WAV、FLAC。",
    )
}

pub(crate) fn preflight(path: &Path) -> Result<()> {
    if let Some(Format::Media { system, .. }) = format(path) {
        if (!cfg!(windows) || !system) && ffmpeg().is_none() {
            return Err(missing());
        }
    }
    Ok(())
}

fn external(input: &File, output: &File, demuxer: &str, stop: &dyn Cancellation) -> Result<()> {
    let mut command = Command::new(ffmpeg().ok_or_else(missing)?);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x08000000);
    let mut source = input.try_clone().map_err(|_| invalid())?;
    source.rewind().map_err(|_| invalid())?;
    // A seekable input descriptor permits MP4s with a trailing moov box.
    // No shell, no source path or network/file protocols, no video output.
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-nostats",
            "-protocol_whitelist",
            "fd",
            "-f",
            demuxer,
            "-i",
            "fd:",
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdin(source)
        .stdout(output.try_clone().map_err(scratch_error)?)
        .stderr(Stdio::null())
        .env_remove("FFREPORT");
    let mut child = command.spawn().map_err(|_| missing())?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(invalid())
                };
            }
            Ok(None) if !stop.is_set() => std::thread::sleep(Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                check(stop)?;
                return Err(invalid());
            }
        }
    }
}

pub(crate) struct Decoded {
    pub file: File,
    pub decoder: &'static str,
}

pub(crate) fn decode(
    path: &Path,
    source: &File,
    previous: Option<&str>,
    stop: &dyn Cancellation,
) -> Result<Decoded> {
    check(stop)?;
    let Some(Format::Media { demuxer, system }) = format(path) else {
        return Err(invalid());
    };
    let mut out = temporary()?;
    out.write_all(&[0; HEADER as usize])
        .map_err(scratch_error)?;
    #[cfg(windows)]
    if system && previous.is_none_or(|name| name == "mf-v1") {
        match foundation::convert(path, &mut out, stop) {
            Ok(()) => {
                return Ok(Decoded {
                    file: finalize(out)?,
                    decoder: "mf-v1",
                });
            }
            Err(err) if err.code != "invalid_audio" || previous.is_some() => return Err(err),
            Err(_) => {
                check(stop)?;
                if ffmpeg().is_none() {
                    return Err(ServiceError::new(
                        "invalid_audio",
                        "Windows 无法解码此录音。请检查音轨和文件格式，或安装 FFmpeg 后重试。",
                    ));
                }
                out.set_len(HEADER).map_err(scratch_error)?;
                out.seek(std::io::SeekFrom::Start(HEADER))
                    .map_err(scratch_error)?;
            }
        }
    }
    if previous.is_some_and(|name| name != "ffmpeg-v1") {
        return Err(ServiceError::request_failed(
            "原解码器不可用，已保留转写记录。",
        ));
    }
    external(source, &out, demuxer, stop)?;
    check(stop)?;
    Ok(Decoded {
        file: finalize(out)?,
        decoder: "ffmpeg-v1",
    })
}
