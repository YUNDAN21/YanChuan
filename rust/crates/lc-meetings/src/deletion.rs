use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use crate::store::{db_error, read_database};
use crate::{MeetingError, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionTarget {
    pub id: String,
    pub title: String,
    #[serde(serialize_with = "crate::path::serialize")]
    pub directory: PathBuf,
}

pub fn meeting_for_deletion(root: &Path, directory: &Path) -> Result<DeletionTarget> {
    let root = resolve(root).map_err(path_error)?;
    let candidate = std::path::absolute(directory).map_err(path_error)?;
    reject_link(&candidate)?;
    let directory = resolve(&candidate).map_err(path_error)?;
    if directory.parent() != Some(root.as_path()) || directory == root {
        return Err(MeetingError::request_failed(
            "只能删除会议记录目录中的单个会议",
        ));
    }
    if !directory.is_dir() || !directory.join("meeting.sqlite3").is_file() {
        return Err(MeetingError::request_failed("会议记录不存在"));
    }
    let mut pending = vec![directory.clone()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(current).map_err(path_error)? {
            let entry = entry.map_err(path_error)?;
            let path = entry.path();
            reject_link(&path)?;
            if entry.file_type().map_err(path_error)?.is_dir() {
                pending.push(path);
            }
        }
    }
    let db = read_database(&directory)?;
    let target = db
        .query_row("SELECT id,title FROM meeting", [], |row| {
            Ok(DeletionTarget {
                id: row.get(0)?,
                title: row.get(1)?,
                directory,
            })
        })
        .optional()
        .map_err(db_error)?;
    target.ok_or_else(|| MeetingError::request_failed("会议记录无效"))
}

pub fn delete_meeting(root: &Path, directory: &Path) -> Result<DeletionTarget> {
    let target = meeting_for_deletion(root, directory)?;
    fs::remove_dir_all(&target.directory).map_err(path_error)?;
    Ok(target)
}

pub(crate) fn path_error(error: io::Error) -> MeetingError {
    MeetingError::request_failed(error.to_string())
}

pub(crate) fn reject_link(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(path_error(error)),
    };
    let is_link = metadata.is_symlink();
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        is_link || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    if is_link {
        return Err(MeetingError::request_failed(
            "会议记录包含链接目录或文件，无法删除",
        ));
    }
    Ok(())
}

// Path.resolve(strict=False) resolves existing ancestors even when a suffix is missing.
pub(crate) fn resolve(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    resolve_absolute(&path)
}

fn resolve_absolute(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let Some(parent) = path.parent() else {
                return Ok(path.to_owned());
            };
            let mut resolved = resolve_absolute(parent)?;
            match path.components().next_back() {
                Some(Component::ParentDir) => {
                    resolved.pop();
                }
                Some(Component::Normal(name)) => resolved.push(name),
                _ => {}
            }
            Ok(resolved)
        }
        Err(error) => Err(error),
    }
}
