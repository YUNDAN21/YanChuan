use std::fs::File;
use std::io::{self, BufWriter};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[cfg(all(target_env = "msvc", target_feature = "crt-static"))]
compile_error!("yanchuan-backend requires the shared UCRT");

unsafe extern "C" {
    fn _dup(fd: i32) -> i32;
    fn _dup2(source: i32, destination: i32) -> i32;
    fn _get_osfhandle(fd: i32) -> isize;
    fn _close(fd: i32) -> i32;
}

pub(crate) fn suppress_error_dialogs() {
    // SAFETY: These flags are valid and the call takes no pointers.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }
}

pub(crate) fn protocol_output() -> io::Result<BufWriter<File>> {
    let stdout = DuplicatedFd::new(1)?;
    let handle = duplicate_handle(fd_handle(stdout.0)?)?;
    stdout.close()?;

    // SAFETY: These are the process-owned standard descriptors. This runs before
    // starting the transport or calling any native library.
    if unsafe { _dup2(2, 1) } < 0 {
        return Err(io::Error::other("unable to redirect CRT stdout"));
    }
    // SAFETY: GetStdHandle returns a borrowed standard handle. SetStdHandle
    // borrows the same live stderr handle for stdout without taking ownership.
    unsafe {
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        if stderr.is_null() || stderr == INVALID_HANDLE_VALUE {
            return Err(io::Error::other("invalid Windows stderr handle"));
        }
        if SetStdHandle(STD_OUTPUT_HANDLE, stderr) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(BufWriter::new(File::from(handle)))
}

fn fd_handle(fd: i32) -> io::Result<HANDLE> {
    // SAFETY: The caller supplies a valid CRT descriptor kept open for the call.
    let handle = unsafe { _get_osfhandle(fd) } as HANDLE;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE || handle as isize == -2 {
        return Err(io::Error::other("invalid CRT handle"));
    }
    Ok(handle)
}

fn duplicate_handle(source: HANDLE) -> io::Result<OwnedHandle> {
    let mut copy = null_mut();
    // SAFETY: The source remains open for the call and copy is writable for one handle.
    unsafe {
        let process = GetCurrentProcess();
        if DuplicateHandle(
            process,
            source,
            process,
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(copy))
    }
}

struct DuplicatedFd(i32);

impl DuplicatedFd {
    fn new(fd: i32) -> io::Result<Self> {
        // SAFETY: fd is an open standard CRT descriptor.
        let copy = unsafe { _dup(fd) };
        if copy < 0 {
            Err(io::Error::other("unable to duplicate CRT descriptor"))
        } else {
            Ok(Self(copy))
        }
    }

    fn close(self) -> io::Result<()> {
        let fd = self.0;
        std::mem::forget(self);
        // SAFETY: fd is an owned CRT descriptor and is closed here exactly once.
        if unsafe { _close(fd) } < 0 {
            Err(io::Error::other("unable to close duplicate CRT descriptor"))
        } else {
            Ok(())
        }
    }
}

impl Drop for DuplicatedFd {
    fn drop(&mut self) {
        // SAFETY: The duplicate is owned by this guard.
        unsafe { _close(self.0) };
    }
}

#[cfg(test)]
pub(crate) fn swap_test_pipes() -> io::Result<()> {
    let saved = DuplicatedFd::new(1)?;
    // SAFETY: The test child owns both descriptors. The first duplicate remains
    // open until both new destinations have their own open descriptors.
    unsafe {
        if _dup2(2, 1) < 0 || _dup2(saved.0, 2) < 0 {
            return Err(io::Error::other("unable to swap CRT pipes"));
        }
        if SetStdHandle(STD_OUTPUT_HANDLE, fd_handle(1)?) == 0
            || SetStdHandle(STD_ERROR_HANDLE, fd_handle(2)?) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    saved.close()
}

#[cfg(test)]
pub(crate) fn write_test_markers() -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::WriteFile;

    unsafe extern "C" {
        fn _write(fd: i32, buffer: *const u8, count: u32) -> i32;
    }

    let crt = b"native-fd-1\n";
    let windows = b"native-std-output-handle\n";
    let mut written = 0;
    // SAFETY: Both input byte buffers remain readable for their lengths. The
    // standard output handles were installed by protocol_output for sync I/O.
    unsafe {
        if _write(1, crt.as_ptr(), crt.len() as u32) != crt.len() as i32
            || WriteFile(
                GetStdHandle(STD_OUTPUT_HANDLE),
                windows.as_ptr(),
                windows.len() as u32,
                &mut written,
                null_mut(),
            ) == 0
            || written != windows.len() as u32
        {
            return Err(io::Error::other("unable to write native test markers"));
        }
    }
    Ok(())
}
