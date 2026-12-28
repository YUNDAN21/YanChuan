use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::LazyLock;

use lc_asr_core::Result;
use parking_lot::Mutex;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX,
    SetErrorMode,
};
use windows_sys::Win32::System::LibraryLoader::{
    AddDllDirectory, GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
};

use crate::native_binding::{
    NativeFunctions, VulkanRegistration, invalid_library, vulkan_load_failed,
};

static DLL_DIRECTORIES: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);
static DLL_MODULES: LazyLock<Mutex<HashMap<PathBuf, Library>>> = LazyLock::new(Mutex::default);

pub(super) fn suppress_error_dialogs() {
    // SAFETY: These are supported flags for the process error mode.
    unsafe {
        SetErrorMode(
            GetErrorMode()
                | SEM_FAILCRITICALERRORS
                | SEM_NOGPFAULTERRORBOX
                | SEM_NOOPENFILEERRORBOX,
        );
    }
}

pub(super) fn load_functions(path: &Path) -> Result<NativeFunctions> {
    let directory = path.parent().ok_or_else(invalid_library)?;
    register_directory_once(directory, |path| {
        let wide = wide_path(path);
        // SAFETY: wide is an absolute, NUL-terminated directory. Its cookie is
        // intentionally kept registered until process exit.
        !unsafe { AddDllDirectory(wide.as_ptr()) }.is_null()
    })
    .map_err(|_| invalid_library())?;
    let crisp = Library::load(path).map_err(|_| invalid_library())?;
    let base =
        Library::load(&path.with_file_name("ggml-base.dll")).map_err(|_| invalid_library())?;
    let registry =
        Library::load(&path.with_file_name("ggml.dll")).map_err(|_| invalid_library())?;

    macro_rules! load_symbols {
        ($($module:ident: $($name:ident),+;)+) => {{
            // SAFETY: Each named export is resolved in its ABI owner using the
            // exact C function pointer type declared in NativeFunctions.
            unsafe {
                NativeFunctions {
                    $($($name: $module.symbol(CStr::from_bytes_with_nul(
                        concat!(stringify!($name), "\0").as_bytes(),
                    ).expect("export is a C string")).ok_or_else(invalid_library)?,)+)+
                }
            }
        }};
    }
    Ok(load_symbols! {
        crisp:
            lc_qwen_abi_version, lc_qwen_open_params_size, lc_qwen_set_greedy, whisper_version,
            crispasr_set_gpu_backend, crispasr_session_open_with_params, crispasr_session_close,
            crispasr_session_set_max_new_tokens, crispasr_session_set_temperature,
            crispasr_session_set_beam_size, crispasr_session_set_best_of, lc_qwen_set_context,
            lc_qwen_device, lc_qwen_language, crispasr_session_transcribe_lang,
            crispasr_session_result_n_segments, crispasr_session_result_segment_text,
            crispasr_session_result_free;
        registry: ggml_backend_register, ggml_backend_dev_count, ggml_backend_dev_get;
        base: ggml_backend_dev_name, ggml_backend_dev_description, ggml_backend_dev_type;
    })
}

pub(super) fn load_vulkan(path: &Path) -> Result<VulkanRegistration> {
    let library = Library::load(path).map_err(|_| vulkan_load_failed())?;
    // SAFETY: This export of ggml-vulkan has the declared C signature.
    unsafe { library.symbol(c"ggml_backend_vk_reg") }.ok_or_else(vulkan_load_failed)
}

fn register_directory_once(
    directory: &Path,
    register: impl FnOnce(&Path) -> bool,
) -> io::Result<()> {
    let mut registered = DLL_DIRECTORIES.lock();
    if !registered.contains(directory) {
        if !register(directory) {
            return Err(io::Error::last_os_error());
        }
        registered.insert(directory.to_owned());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Library(HMODULE);

// SAFETY: HMODULE names an OS module usable from any thread, and load() keeps
// the reference alive until process exit. Access to the map is synchronized.
unsafe impl Send for Library {}

impl Library {
    fn load(path: &Path) -> io::Result<Self> {
        let mut modules = DLL_MODULES.lock();
        if let Some(&module) = modules.get(path) {
            return Ok(module);
        }
        let wide = wide_path(path);
        // SAFETY: wide is an absolute, NUL-terminated path. These flags
        // constrain dependency resolution to the DLL directory and safe search roots.
        let handle = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let module = Self(handle);
        modules.insert(path.to_owned(), module);
        Ok(module)
    }

    unsafe fn symbol<T: Copy>(self, name: &CStr) -> Option<T> {
        const { assert!(size_of::<T>() == size_of::<unsafe extern "system" fn() -> isize>()) };
        // SAFETY: The module is pinned and name is a NUL-terminated export name.
        let address = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }?;
        // SAFETY: The caller supplies the exact function pointer type of this export.
        Some(unsafe { std::mem::transmute_copy(&address) })
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

pub(super) fn model_path_without_verbatim_prefix(path: PathBuf) -> PathBuf {
    // Python's resolve removes the extended prefix for ordinary drive and UNC paths.
    // Preserve it for long paths so the runtime can still open them via CreateFileW.
    if path.as_os_str().encode_wide().count() >= 260 {
        return path;
    }
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path;
    };
    let mut resolved = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut root = OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            PathBuf::from(root)
        }
        _ => return path,
    };
    if matches!(components.clone().next(), Some(Component::RootDir)) {
        components.next();
    }
    resolved.extend(components);
    resolved
}

pub(super) fn file_identity(file: &File) -> io::Result<(u64, u128)> {
    let mut identity = FILE_ID_INFO::default();
    // SAFETY: The file owns a live handle and identity has the size and layout
    // required for FileIdInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut identity as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
    {
        return Ok((
            identity.VolumeSerialNumber,
            u128::from_le_bytes(identity.FileId.Identifier),
        ));
    }
    // Some file systems only expose the legacy 64-bit file identifier.
    let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file owns a live handle and legacy is valid writable storage.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut legacy) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u128::from(legacy.nFileIndexHigh) << 32) | u128::from(legacy.nFileIndexLow);
    Ok((u64::from(legacy.dwVolumeSerialNumber), index))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn test_repeated_loads_register_the_dll_folder_once() {
        let directory = crate::test_support::TestDir::new();
        let invalid = directory.path().join("crispasr.dll");
        std::fs::write(&invalid, b"not a library").unwrap();
        let path = directory.path().canonicalize().unwrap();
        let registrations = Cell::new(0);
        for _ in 0..3 {
            register_directory_once(&path, |registered| {
                assert_eq!(registered, path);
                registrations.set(registrations.get() + 1);
                true
            })
            .unwrap();
            let error = crate::NativeBinding::load(&invalid).err().unwrap();
            assert_eq!(error.code, "native_library_invalid");
            assert_eq!(error.message, "原生运行库或必要 DLL 缺失／不兼容。");
        }
        assert_eq!(registrations.get(), 1);
    }
}
