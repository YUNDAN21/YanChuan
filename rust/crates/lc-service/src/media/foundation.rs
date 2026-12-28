//! Load the optional Windows media components only during file import.
//! Systems without the Media Feature Pack can still start and use WAV/FLAC.
use super::{check, invalid, scratch_error};
use crate::{Result, ServiceError};
use lc_asr_core::Cancellation;
use std::{
    ffi::{CStr, c_void},
    io::Write,
    path::Path,
};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    },
    core::{HRESULT, HSTRING, Interface, PCWSTR},
};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

struct Library(HMODULE);
impl Library {
    fn load(name: &str) -> Result<Self> {
        let name = HSTRING::from(name);
        // SAFETY: static system DLL name, no application or current-directory search.
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(invalid());
        }
        Ok(Self(module))
    }
    fn symbol(&self, name: &CStr) -> Result<unsafe extern "system" fn() -> isize> {
        // SAFETY: the library outlives all calls and all COM objects it creates.
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }.ok_or_else(invalid)
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Shutdown(unsafe extern "system" fn() -> HRESULT);
impl Drop for Shutdown {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.0)();
        }
    }
}

type CreateFile = unsafe extern "system" fn(
    MF_FILE_ACCESSMODE,
    MF_FILE_OPENMODE,
    MF_FILE_FLAGS,
    PCWSTR,
    *mut *mut c_void,
) -> HRESULT;
type CreateReader =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
type CreateType = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;

fn failed(_: windows::core::Error) -> ServiceError {
    invalid()
}

pub(super) fn convert(
    path: &Path,
    output: &mut std::fs::File,
    stop: &dyn Cancellation,
) -> Result<()> {
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let platform = Library::load("mfplat.dll")?;
    let readwrite = Library::load("mfreadwrite.dll")?;
    let name = HSTRING::from(path.as_os_str());
    // SAFETY: signatures match the Windows SDK. Each out pointer is owned by
    // a typed COM interface on success. Drop order releases interfaces before
    // shutting down Media Foundation, the apartment and the two DLL handles.
    unsafe {
        let startup: unsafe extern "system" fn(u32, u32) -> HRESULT =
            std::mem::transmute(platform.symbol(c"MFStartup")?);
        let shutdown: unsafe extern "system" fn() -> HRESULT =
            std::mem::transmute(platform.symbol(c"MFShutdown")?);
        let create_file: CreateFile = std::mem::transmute(platform.symbol(c"MFCreateFile")?);
        let create_type: CreateType = std::mem::transmute(platform.symbol(c"MFCreateMediaType")?);
        let create_reader: CreateReader =
            std::mem::transmute(readwrite.symbol(c"MFCreateSourceReaderFromByteStream")?);
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(failed)?;
        let _apartment = Apartment;
        startup(MF_VERSION, MFSTARTUP_NOSOCKET)
            .ok()
            .map_err(failed)?;
        let _shutdown = Shutdown(shutdown);
        let mut raw = std::ptr::null_mut();
        create_file(
            MF_ACCESSMODE_READ,
            MF_OPENMODE_FAIL_IF_NOT_EXIST,
            MF_FILEFLAGS_NONE,
            PCWSTR(name.as_ptr()),
            &mut raw,
        )
        .ok()
        .map_err(failed)?;
        let stream = IMFByteStream::from_raw(raw);
        create_reader(stream.as_raw(), std::ptr::null_mut(), &mut raw)
            .ok()
            .map_err(failed)?;
        let reader = IMFSourceReader::from_raw(raw);
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(failed)?;
        reader.SetStreamSelection(AUDIO, true).map_err(failed)?;
        create_type(&mut raw).ok().map_err(failed)?;
        let target = IMFMediaType::from_raw(raw);
        target
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
            .map_err(failed)?;
        target
            .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
            .map_err(failed)?;
        for (key, value) in [
            (MF_MT_AUDIO_NUM_CHANNELS, 1),
            (MF_MT_AUDIO_BITS_PER_SAMPLE, 16),
            (MF_MT_AUDIO_SAMPLES_PER_SECOND, 16000),
            (MF_MT_AUDIO_BLOCK_ALIGNMENT, 2),
            (MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 32000),
        ] {
            target.SetUINT32(&key, value).map_err(failed)?;
        }
        reader
            .SetCurrentMediaType(AUDIO, None, &target)
            .map_err(failed)?;
        let mut first = true;
        let mut empty = 0;
        loop {
            check(stop)?;
            let mut sample = None;
            let mut flags = 0;
            reader
                .ReadSample(AUDIO, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(failed)?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_STREAMTICK.0) as u32 != 0 {
                return Err(invalid());
            }
            if first || flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                let current = reader.GetCurrentMediaType(AUDIO).map_err(failed)?;
                if current.GetGUID(&MF_MT_SUBTYPE).map_err(failed)? != MFAudioFormat_PCM
                    || current
                        .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                        .map_err(failed)?
                        != 1
                    || current
                        .GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)
                        .map_err(failed)?
                        != 16
                    || current
                        .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                        .map_err(failed)?
                        != 16000
                {
                    return Err(invalid());
                }
                first = false;
            }
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer().map_err(failed)?;
                let mut ptr = std::ptr::null_mut();
                let mut length = 0;
                buffer
                    .Lock(&mut ptr, None, Some(&mut length))
                    .map_err(failed)?;
                // The slice is valid only until Unlock, including on a write error.
                let result = if length == 0 {
                    Ok(())
                } else if ptr.is_null() || length % 2 != 0 {
                    Err(invalid())
                } else {
                    output
                        .write_all(std::slice::from_raw_parts(ptr, length as usize))
                        .map_err(scratch_error)
                };
                buffer.Unlock().map_err(failed)?;
                result?;
                empty = 0;
            } else {
                empty += 1;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
            if empty > 256 {
                return Err(invalid());
            }
        }
    }
    Ok(())
}
