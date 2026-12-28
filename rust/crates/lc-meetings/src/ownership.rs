//! Advisory ownership shared with Python. The stable sidecar is never unlinked:
//! deleting a lock file would let a second writer lock a different file.
use crate::{
    Result,
    deletion::{path_error, reject_link},
};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
    path::Path,
};

pub fn try_acquire(path: &Path) -> Result<Option<File>> {
    reject_link(path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(path_error)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(path_error(e)),
    }
}

pub fn acquire(path: &Path) -> io::Result<File> {
    reject_link(path).map_err(|_| io::Error::other("无效的锁路径"))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}
