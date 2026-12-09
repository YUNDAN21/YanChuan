use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use lc_capture::RecordingReceiver;
use lc_meetings::recordings::{
    MeetingRecording, RecordingFile, plan_recording_retention, recording_files, repair_recording,
};
use uuid::Uuid;

use crate::{RecordingRetentionPreview, Result, ServiceError};

pub(crate) const REPAIR_WARNING: &str = "部分原始录音修复失败，请检查会议目录权限和磁盘空间。";
pub(crate) const RETENTION_WARNING: &str = "较早的原始录音清理失败，请检查文件占用和目录权限。";

pub(crate) struct Receiver(pub Arc<MeetingRecording>);

impl RecordingReceiver for Receiver {
    fn append_pcm(&self, pcm: &[u8]) -> io::Result<()> {
        self.0.append_pcm(pcm);
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        self.0.finish();
        Ok(())
    }
}

pub(crate) fn recover(root: &Path, mut warn: impl FnMut(&str)) {
    match recording_files(root) {
        Ok(files) => {
            for file in files {
                if let Some(directory) = file.path.parent()
                    && repair_recording(directory).is_err()
                {
                    warn(REPAIR_WARNING);
                }
            }
        }
        Err(_) => warn(REPAIR_WARNING),
    }
}

#[derive(PartialEq, Eq)]
struct FileVersion {
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Preview {
    token: String,
    mode: String,
    count: i64,
    versions: Vec<FileVersion>,
}

impl Preview {
    fn new(token: String, mode: &str, count: i64, plan: &[RecordingFile]) -> Result<Self> {
        let versions = plan
            .iter()
            .map(|item| {
                let modified = item
                    .path
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .map_err(|error| ServiceError::request_failed(error.to_string()))?;
                Ok(FileVersion {
                    path: item.path.clone(),
                    bytes: item.bytes,
                    modified,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            token,
            mode: mode.into(),
            count,
            versions,
        })
    }

    pub fn create(
        root: &Path,
        mode: &str,
        count: i64,
        active: &[PathBuf],
    ) -> Result<(Self, RecordingRetentionPreview)> {
        let plan = plan_recording_retention(root, mode, count, active)?;
        let token = Uuid::new_v4().simple().to_string();
        let preview = Self::new(token.clone(), mode, count, &plan)?;
        let dto = RecordingRetentionPreview {
            token,
            deletion_count: plan.len() as u64,
            total_bytes: plan.iter().map(|file| file.bytes).sum(),
        };
        Ok((preview, dto))
    }

    pub fn confirm(
        previous: Option<&Self>,
        confirmation: Option<&str>,
        mode: &str,
        count: i64,
        plan: &[RecordingFile],
    ) -> Result<()> {
        if plan.is_empty() {
            return Ok(());
        }
        if let Some(confirmation) = confirmation
            && previous == Some(&Self::new(confirmation.into(), mode, count, plan)?)
        {
            return Ok(());
        }
        Err(ServiceError::request_failed(
            "录音清理范围已变化，请重新预览并确认删除",
        ))
    }
}
