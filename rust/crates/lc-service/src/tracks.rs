//! A single stereo recording, with microphone first and system sound second.
//! Compressed sessions retain the recoverable WAV until finalization succeeds.
use crate::{Result, ServiceError, file_input::FileInput, media};
use lc_asr_core::Cancellation;
use lc_meetings::recordings::{OPUS_FILENAME, stereo_recording, wav_header};
use std::time::Duration;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    process::{Command, Stdio},
};

fn invalid() -> ServiceError {
    ServiceError::request_failed("录音解码失败，请检查文件和本机 FFmpeg。")
}

fn transcode(input: &File, output: &File, args: &[&str], stop: &dyn Cancellation) -> Result<()> {
    let mut cmd = Command::new(media::ffmpeg().ok_or_else(invalid)?);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
    let mut src = input.try_clone().map_err(|_| invalid())?;
    src.rewind().map_err(|_| invalid())?;
    let mut child = cmd
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "pipe",
        ])
        .args(args)
        .arg("pipe:1")
        .env_remove("FFREPORT")
        .stdin(src)
        .stdout(output.try_clone().map_err(|_| invalid())?)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| invalid())?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(invalid())
                };
            }
            Ok(None) if !stop.is_set() => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(invalid());
            }
        }
    }
}
pub(crate) fn decode(file: &File, stop: &dyn Cancellation) -> Result<File> {
    let mut pcm = media::temporary()?;
    pcm.write_all(&[0; 44]).map_err(|_| invalid())?;
    transcode(
        file,
        &pcm,
        &[
            "-f", "ogg", "-i", "pipe:0", "-map", "0:a:0", "-ac", "2", "-ar", "16000", "-f", "s16le",
        ],
        stop,
    )?;
    let bytes = pcm
        .metadata()
        .map_err(|_| invalid())?
        .len()
        .saturating_sub(44);
    if bytes == 0 || bytes % 4 != 0 {
        return Err(invalid());
    }
    let header = wav_header(bytes, 2).map_err(|_| invalid())?;
    pcm.rewind()
        .and_then(|_| pcm.write_all(&header))
        .and_then(|_| pcm.rewind())
        .map_err(|_| invalid())?;
    Ok(pcm)
}
pub(crate) fn compress(path: &Path, kbps: u32, stop: &dyn Cancellation) -> Result<()> {
    if kbps == 0 || !path.is_file() {
        return Ok(());
    }
    let dir = path.parent().ok_or_else(invalid)?;
    let _lock = lc_meetings::ownership::try_acquire(&dir.join(".lc-recording.lock"))?
        .ok_or_else(invalid)?;
    let mut file = FileInput::open(path)?;
    if !stereo_recording(&mut file).map_err(|_| invalid())? {
        return Ok(());
    }
    if !crate::config::supported_recording_kbps(kbps) {
        return Err(invalid());
    }
    let size = file.metadata().map_err(|_| invalid())?.len();
    let target = dir.join(OPUS_FILENAME);
    let temp = dir.join(format!(".recording-{}.part", uuid::Uuid::new_v4()));
    let out = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| invalid())?;
    let result = (|| {
        // Family 255 encodes two uncoupled mono streams. Joint stereo could
        // otherwise leak the remote voice into a silent microphone.
        let rate = format!("{}k", kbps * 2);
        transcode(
            &file,
            &out,
            &[
                "-f",
                "wav",
                "-i",
                "pipe:0",
                "-map",
                "0:a:0",
                "-c:a",
                "libopus",
                "-application",
                "voip",
                "-vbr",
                "constrained",
                "-mapping_family",
                "255",
                "-b:a",
                &rate,
                "-f",
                "opus",
            ],
            stop,
        )?;
        out.sync_all().map_err(|_| invalid())?;
        let mut head = [0u8; 51];
        let mut probe = &out;
        probe
            .rewind()
            .and_then(|_| probe.read_exact(&mut head))
            .map_err(|_| invalid())?;
        if &head[28..36] != b"OpusHead" || head[46..51] != [255, 2, 0, 0, 1] {
            return Err(invalid());
        }
        let checked = decode(&out, stop)?;
        if checked.metadata().map_err(|_| invalid())?.len() != size || stop.is_set() {
            return Err(invalid());
        }
        drop(checked);
        drop(out);
        drop(file);
        // Do not overwrite a pre-existing recording. Publish only a closed file.
        fs::hard_link(&temp, &target).map_err(|_| invalid())?;
        if fs::remove_file(path).is_err() {
            let _ = fs::remove_file(&target);
            return Err(invalid());
        }
        Ok(())
    })();
    let _ = fs::remove_file(&temp);
    result
}

/// Serve a seekable mono WAV without materialising three extra files. Offsets
/// are in the virtual stream and may be odd or straddle the RIFF header.
pub(crate) fn range(
    file: &mut File,
    mode: &str,
    offset: u64,
    length: u64,
) -> io::Result<(u64, Vec<u8>)> {
    let frames = file.metadata()?.len().saturating_sub(44) / 4;
    let size = 44 + frames * 2;
    let end = size.min(offset.saturating_add(length));
    if end <= offset {
        return Ok((size, vec![]));
    }
    let mut bytes = Vec::with_capacity((end - offset) as usize);
    if offset < 44 {
        bytes.extend_from_slice(&wav_header(size - 44, 1)?[offset as usize..end.min(44) as usize]);
    }
    if end > 44 {
        let first = offset.saturating_sub(44) / 2;
        let count = (end - 44).div_ceil(2) - first;
        let mut input = vec![0; count as usize * 4];
        file.seek(SeekFrom::Start(44 + first * 4))?;
        file.read_exact(&mut input)?;
        let samples = input.chunks_exact(4).flat_map(|p| {
            let mic = i16::from_le_bytes([p[0], p[1]]);
            let system = i16::from_le_bytes([p[2], p[3]]);
            let sample = match mode {
                "microphone" => mic,
                "system" => system,
                _ => ((mic as i32 + system as i32) / 2) as i16,
            };
            sample.to_le_bytes()
        });
        bytes.extend(
            samples
                .skip((offset.saturating_sub(44) % 2) as usize)
                .take((end - offset.max(44)) as usize),
        );
    }
    Ok((size, bytes))
}

#[derive(Default)]
pub(crate) struct Playback(Option<((String, i64), File)>);
impl Playback {
    pub fn open(&mut self, input: &File) -> Result<File> {
        self.open_with(input, &lc_capture::StopSignal::default())
    }

    pub fn open_with(&mut self, input: &File, stop: &dyn Cancellation) -> Result<File> {
        let key = crate::file_input::identity(input).ok_or_else(invalid)?;
        if !self.0.as_ref().is_some_and(|(k, _)| *k == key) {
            self.0 = Some((key, decode(input, stop)?));
        }
        self.0
            .as_ref()
            .unwrap()
            .1
            .try_clone()
            .map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lc_meetings::recordings::{MeetingRecording, recording_path, repair_recording};
    #[test]
    fn dual_wav_repair_range_and_opus() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&dir).unwrap();
        let recorder = MeetingRecording::new(&dir, std::sync::Arc::new(|e| panic!("{e}")), None);
        let frames = 48_113;
        let raw: Vec<u8> = (0..frames)
            .flat_map(|i| {
                let x = ((i as f32 * 0.17).sin() * 12000.) as i16;
                let pair = if i < 24000 { [x, 0] } else { [0, x] };
                pair.into_iter().flat_map(i16::to_le_bytes)
            })
            .collect();
        recorder.append_stereo(&raw);
        recorder.finish();
        assert_eq!(recorder.frames(), frames);
        let path = recorder.path();
        OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(&[1, 2, 3])
            .unwrap();
        repair_recording(&dir).unwrap();
        let mut f = File::open(path).unwrap();
        assert!(stereo_recording(&mut f).unwrap());
        for (track, channel) in [("microphone", 0), ("system", 1), ("mix", 2)] {
            let mut expected = wav_header(frames * 2, 1).unwrap().to_vec();
            for p in raw.chunks_exact(4) {
                let x = i16::from_le_bytes([p[0], p[1]]);
                let y = i16::from_le_bytes([p[2], p[3]]);
                expected.extend([x, y, (x + y) / 2][channel].to_le_bytes());
            }
            for off in [
                0,
                3,
                43,
                44,
                45,
                100,
                64001,
                frames * 2 + 42,
                frames * 2 + 44,
            ] {
                let (size, bytes) = range(&mut f, track, off, 8191).unwrap();
                assert_eq!(size, expected.len() as u64);
                assert_eq!(
                    bytes,
                    &expected[off as usize..(off + 8191).min(size) as usize]
                )
            }
        }
        drop(f);
        if media::ffmpeg().is_some() {
            let stop = lc_capture::StopSignal::default();
            assert!(recorder.complete_stereo());
            let cancelled = lc_capture::StopSignal::default();
            cancelled.set();
            assert!(compress(path, 16, &cancelled).is_err());
            assert_eq!(&fs::read(path).unwrap()[44..], raw);
            assert!(!dir.join(OPUS_FILENAME).exists());
            for kbps in [16, 24, 32, 64] {
                if !path.exists() {
                    fs::write(
                        path,
                        [wav_header(frames * 4, 2).unwrap().as_slice(), &raw].concat(),
                    )
                    .unwrap()
                }
                compress(path, kbps, &stop).unwrap();
                assert!(!path.exists());
                let path = recording_path(&dir).unwrap().unwrap();
                assert!(path.ends_with(OPUS_FILENAME));
                repair_recording(&dir).unwrap();
                let mut audio = decode(&File::open(&path).unwrap(), &stop).unwrap();
                for (track, position) in [("system", 0), ("microphone", 24000)] {
                    let (_, bytes) =
                        range(&mut audio, track, 44 + 2 * (position + 8000), 16000).unwrap();
                    let peak = bytes
                        .chunks_exact(2)
                        .map(|p| i16::from_le_bytes([p[0], p[1]]).unsigned_abs())
                        .max()
                        .unwrap();
                    assert!(peak < 100, "{track} {peak}");
                    let (_, bytes) =
                        range(&mut audio, track, 44 + 2 * (24000 - position + 8000), 16000)
                            .unwrap();
                    assert!(
                        bytes
                            .chunks_exact(2)
                            .any(|p| i16::from_le_bytes([p[0], p[1]]).unsigned_abs() > 3000)
                    );
                }
                fs::remove_file(path).unwrap();
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
