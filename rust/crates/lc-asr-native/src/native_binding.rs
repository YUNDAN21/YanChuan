use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::ptr::{self, NonNull};

use lc_asr_core::{AsrError, Recognition, Result, SAMPLE_RATE};
use lc_pycompat::strip;
use parking_lot::Mutex;

use crate::NativeQwenOptions;

pub const RUNTIME_VERSION: &str = "CrispASR 0.8.45 + LiveCaptions ABI 1";

static OPEN_LOCK: Mutex<()> = Mutex::new(());

type Handle = *mut c_void;
pub type VulkanRegistration = unsafe extern "C" fn() -> *mut c_void;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct OpenParams {
    pub abi_version: i32,
    pub n_threads: i32,
    pub use_gpu: i32,
    pub verbosity: i32,
    pub flash_attn: i32,
    pub n_gpu_layers: i32,
    pub reserved: [i32; 6],
}

const _: () = assert!(size_of::<OpenParams>() == 48);

/// The exported CrispASR and GGML functions required by the pinned binding.
#[derive(Clone, Copy)]
pub struct NativeFunctions {
    pub lc_qwen_abi_version: unsafe extern "C" fn() -> i32,
    pub lc_qwen_open_params_size: unsafe extern "C" fn() -> i32,
    pub lc_qwen_set_greedy: unsafe extern "C" fn(Handle, i32) -> i32,
    pub whisper_version: unsafe extern "C" fn() -> *const c_char,
    pub crispasr_set_gpu_backend: unsafe extern "C" fn(*const c_char),
    pub crispasr_session_open_with_params:
        unsafe extern "C" fn(*const c_char, *const c_char, *const OpenParams) -> Handle,
    pub crispasr_session_close: unsafe extern "C" fn(Handle),
    pub crispasr_session_set_max_new_tokens: unsafe extern "C" fn(Handle, i32) -> i32,
    pub crispasr_session_set_temperature: unsafe extern "C" fn(Handle, f32, u64) -> i32,
    pub crispasr_session_set_beam_size: unsafe extern "C" fn(Handle, i32) -> i32,
    pub crispasr_session_set_best_of: unsafe extern "C" fn(Handle, i32) -> i32,
    pub lc_qwen_set_context: unsafe extern "C" fn(Handle, *const c_char) -> i32,
    pub lc_qwen_device: unsafe extern "C" fn(Handle) -> *const c_char,
    pub lc_qwen_language: unsafe extern "C" fn(Handle) -> *const c_char,
    pub crispasr_session_transcribe_lang:
        unsafe extern "C" fn(Handle, *const f32, i32, *const c_char) -> Handle,
    pub crispasr_session_result_n_segments: unsafe extern "C" fn(Handle) -> i32,
    pub crispasr_session_result_segment_text: unsafe extern "C" fn(Handle, i32) -> *const c_char,
    pub crispasr_session_result_free: unsafe extern "C" fn(Handle),
    pub ggml_backend_register: unsafe extern "C" fn(Handle),
    pub ggml_backend_dev_count: unsafe extern "C" fn() -> usize,
    pub ggml_backend_dev_get: unsafe extern "C" fn(usize) -> Handle,
    pub ggml_backend_dev_name: unsafe extern "C" fn(Handle) -> *const c_char,
    pub ggml_backend_dev_description: unsafe extern "C" fn(Handle) -> *const c_char,
    pub ggml_backend_dev_type: unsafe extern "C" fn(Handle) -> i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDevice {
    pub name: String,
    pub description: String,
    pub device_type: i32,
}

enum VulkanSource {
    #[cfg(windows)]
    Library(PathBuf),
    Function(Option<VulkanRegistration>),
}

pub struct NativeBinding {
    functions: NativeFunctions,
    vulkan: VulkanSource,
}

/// Disable Windows critical-error, crash and missing-file dialogs for this process.
pub fn suppress_error_dialogs() {
    #[cfg(windows)]
    let _ = catch_unwind(crate::windows::suppress_error_dialogs);
}

impl NativeBinding {
    /// Load the pinned runtime from an explicit path to crispasr.dll.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(AsrError::new(
                "native_library_missing",
                "找不到原生识别运行库。",
            ));
        }
        ffi_entry(invalid_library, || {
            #[cfg(windows)]
            {
                suppress_error_dialogs();
                let path = path.canonicalize().map_err(|_| invalid_library())?;
                let functions = crate::windows::load_functions(&path)?;
                Self::checked(
                    functions,
                    VulkanSource::Library(path.with_file_name("ggml-vulkan.dll")),
                )
            }
            #[cfg(not(windows))]
            Err(invalid_library())
        })
    }

    /// Create a binding with an injected ABI, without loading any DLL.
    ///
    /// # Safety
    /// All functions must implement the pinned C ABI, honor its ownership and
    /// pointer contracts, remain callable for the binding and every session's
    /// lifetime, and support calls from the same threads as the real runtime.
    pub unsafe fn from_functions(
        functions: NativeFunctions,
        vulkan: Option<VulkanRegistration>,
    ) -> Result<Self> {
        ffi_entry(invalid_library, || {
            Self::checked(functions, VulkanSource::Function(vulkan))
        })
    }

    fn checked(functions: NativeFunctions, vulkan: VulkanSource) -> Result<Self> {
        // SAFETY: Table construction guarantees the ABI and a static version string.
        let compatible = unsafe {
            (functions.lc_qwen_abi_version)() == 1
                && (functions.lc_qwen_open_params_size)() == size_of::<OpenParams>() as i32
                && native_string((functions.whisper_version)(), abi_mismatch)? == "0.8.45"
        };
        if !compatible {
            return Err(abi_mismatch());
        }
        Ok(Self { functions, vulkan })
    }

    /// Enumerate the devices already registered in GGML, without loading Vulkan.
    pub fn devices(&self) -> Result<Vec<NativeDevice>> {
        ffi_entry(invalid_library, || {
            let _lock = OPEN_LOCK.lock();
            self.enumerate_devices(false)
        })
    }

    /// Open a model with the requested device and greedy generation budget.
    pub fn open(&self, options: &NativeQwenOptions) -> Result<NativeSession> {
        options.validate()?;
        ffi_entry(invalid_library, || {
            let _lock = OPEN_LOCK.lock();
            self.open_locked(options)
        })
    }

    fn open_locked(&self, options: &NativeQwenOptions) -> Result<NativeSession> {
        let (selected, description) = if options.device == "cpu" {
            ("CPU".into(), "CPU".into())
        } else {
            self.register_vulkan()?;
            let device = self
                .enumerate_devices(true)?
                .into_iter()
                .filter(|device| options.device == "vulkan" || device.name == options.device)
                .min_by(|a, b| (a.device_type != 1, &a.name).cmp(&(b.device_type != 1, &b.name)))
                .ok_or_else(|| {
                    AsrError::new("vulkan_unavailable", "没有可用的指定 Vulkan GPU。")
                })?;
            (device.name, device.description)
        };
        let model_path =
            model_path(&options.model_path).ok_or_else(|| model_load_failed(&selected))?;
        let backend = c_string(&selected.to_lowercase());
        let params = OpenParams {
            abi_version: 2,
            n_threads: options.threads,
            use_gpu: i32::from(selected != "CPU"),
            verbosity: 0,
            flash_attn: 1,
            n_gpu_layers: -1,
            reserved: [0; 6],
        };
        let functions = self.functions;
        // SAFETY: The C strings and params live through both calls. OPEN_LOCK
        // protects the process-wide backend preference until session creation.
        let handle = unsafe {
            (functions.crispasr_set_gpu_backend)(backend.as_ptr());
            (functions.crispasr_session_open_with_params)(
                model_path.as_ptr(),
                c"qwen3".as_ptr(),
                &params,
            )
        };
        let handle = NonNull::new(handle).ok_or_else(|| model_load_failed(&selected))?;
        let mut session = NativeSession {
            functions,
            handle,
            device: String::new(),
            description,
        };
        // SAFETY: The live session owns the returned C string during this read.
        let actual =
            unsafe { native_string((functions.lc_qwen_device)(handle.as_ptr()), invalid_library)? };
        if actual.to_lowercase() != selected.to_lowercase() {
            return Err(AsrError::new(
                "gpu_fallback_rejected",
                format!("请求 {selected}，运行库实际使用 {actual}。"),
            ));
        }
        session.set_greedy(options.max_new_tokens, "原生贪心解码设置失败。")?;
        session.device = actual;
        Ok(session)
    }

    fn register_vulkan(&self) -> Result<()> {
        let register = match &self.vulkan {
            #[cfg(windows)]
            VulkanSource::Library(path) => crate::windows::load_vulkan(path)?,
            VulkanSource::Function(function) => function.ok_or_else(vulkan_load_failed)?,
        };
        // SAFETY: OPEN_LOCK covers enumeration and registration. The runtime
        // provides one live device for each index in the reported range.
        unsafe {
            let functions = self.functions;
            for index in 0..(functions.ggml_backend_dev_count)() {
                let device = (functions.ggml_backend_dev_get)(index);
                let name = native_string(
                    (functions.ggml_backend_dev_name)(device),
                    vulkan_load_failed,
                )?;
                if name.starts_with("Vulkan") {
                    return Ok(());
                }
            }
            let registry = register();
            if registry.is_null() {
                return Err(vulkan_load_failed());
            }
            (functions.ggml_backend_register)(registry);
        }
        Ok(())
    }

    fn enumerate_devices(&self, vulkan_only: bool) -> Result<Vec<NativeDevice>> {
        let functions = self.functions;
        let mut devices = Vec::new();
        // SAFETY: The caller holds OPEN_LOCK. Each index is within the current
        // registry count and the strings are copied while the device is live.
        unsafe {
            for index in 0..(functions.ggml_backend_dev_count)() {
                let device = (functions.ggml_backend_dev_get)(index);
                let name =
                    native_string((functions.ggml_backend_dev_name)(device), invalid_library)?;
                if !vulkan_only || name.starts_with("Vulkan") {
                    let device_type = (functions.ggml_backend_dev_type)(device);
                    let description = native_string(
                        (functions.ggml_backend_dev_description)(device),
                        invalid_library,
                    )?;
                    devices.push(NativeDevice {
                        name,
                        description,
                        device_type,
                    });
                }
            }
        }
        Ok(devices)
    }
}

/// Owns one runtime session. Dropping it calls the native session close function.
pub struct NativeSession {
    functions: NativeFunctions,
    handle: NonNull<c_void>,
    device: String,
    description: String,
}

// SAFETY: CrispASR sessions can move between caller threads. Exclusive access
// is required to call the runtime, and the function pointers stay loaded.
unsafe impl Send for NativeSession {}

impl NativeSession {
    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn device_name(&self) -> &str {
        &self.description
    }

    pub fn recognize(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        context: &str,
    ) -> Result<Recognition> {
        ffi_entry(inference_failed, || {
            let functions = self.functions;
            let handle = self.handle.as_ptr();
            let context = c_string(context);
            // SAFETY: The handle is live and the context C string outlives the call.
            if unsafe { (functions.lc_qwen_set_context)(handle, context.as_ptr()) } != 0 {
                return Err(AsrError::new("native_parameter_failed", "上下文设置失败。"));
            }
            let language = language
                .filter(|language| !language.is_empty())
                .map(c_string);
            let hint = language
                .as_ref()
                .map_or(ptr::null(), |language| language.as_ptr());
            let count = i32::try_from(samples.len()).map_err(|_| inference_failed())?;
            // SAFETY: samples has count contiguous values and the optional hint
            // points to a live C string. Both inputs are borrowed for this call.
            let result = unsafe {
                (functions.crispasr_session_transcribe_lang)(handle, samples.as_ptr(), count, hint)
            };
            let handle_result = NonNull::new(result).ok_or_else(inference_failed)?;
            let result = Transcription {
                handle: handle_result,
                free: functions.crispasr_session_result_free,
            };
            let mut text = String::new();
            // SAFETY: The result guard owns the result through the text reads.
            // The session remains live and exclusively borrowed during language detection.
            let detected = unsafe {
                for index in
                    0..(functions.crispasr_session_result_n_segments)(result.handle.as_ptr())
                {
                    let segment = (functions.crispasr_session_result_segment_text)(
                        result.handle.as_ptr(),
                        index,
                    );
                    text.push_str(&native_string(segment, invalid_inference_text)?);
                }
                native_string((functions.lc_qwen_language)(handle), invalid_inference_text)?
            };
            Ok(Recognition {
                text: strip(&text).into(),
                language: strip(&detected).into(),
            })
        })
    }

    pub fn warmup(&mut self, max_new_tokens: i32) -> Result<()> {
        ffi_entry(inference_failed, || {
            self.set_greedy(1, "原生预热参数设置失败。")?;
            let warmed = self.recognize(&[0.0; SAMPLE_RATE as usize], Some("zh"), "");
            self.set_greedy(max_new_tokens, "原生生成上限恢复失败。")?;
            warmed.map(|_| ())
        })
    }

    fn set_greedy(&mut self, maximum: i32, message: &str) -> Result<()> {
        // SAFETY: The handle is live and exclusively borrowed.
        if unsafe { (self.functions.lc_qwen_set_greedy)(self.handle.as_ptr(), maximum) } != 0 {
            return Err(AsrError::new("native_parameter_failed", message));
        }
        Ok(())
    }
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: This guard owns the live session and closes it exactly once.
            unsafe { (self.functions.crispasr_session_close)(self.handle.as_ptr()) };
        }));
    }
}

struct Transcription {
    handle: NonNull<c_void>,
    free: unsafe extern "C" fn(Handle),
}

impl Drop for Transcription {
    fn drop(&mut self) {
        // SAFETY: This guard owns a non-null result and frees it exactly once.
        unsafe { (self.free)(self.handle.as_ptr()) };
    }
}

fn ffi_entry<T>(error: fn() -> AsrError, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(operation)).unwrap_or_else(|_| Err(error()))
}

unsafe fn native_string(pointer: *const c_char, error: fn() -> AsrError) -> Result<String> {
    if pointer.is_null() {
        return Err(error());
    }
    // SAFETY: The caller guarantees readable NUL-terminated bytes for this read.
    let bytes = unsafe { CStr::from_ptr(pointer) };
    bytes.to_str().map(str::to_owned).map_err(|_| error())
}

fn c_string(value: &str) -> CString {
    // ctypes passes embedded NULs through; the C consumers see only the prefix.
    let prefix = value.split_once('\0').map_or(value, |(prefix, _)| prefix);
    CString::new(prefix).expect("prefix contains no NUL")
}

fn model_path(path: &Path) -> Option<CString> {
    let resolved = path
        .canonicalize()
        .or_else(|_| std::path::absolute(path))
        .ok()?;
    #[cfg(windows)]
    let resolved = crate::windows::model_path_without_verbatim_prefix(resolved);
    resolved.to_str().map(c_string)
}

pub(crate) fn invalid_library() -> AsrError {
    AsrError::new(
        "native_library_invalid",
        "原生运行库或必要 DLL 缺失／不兼容。",
    )
}

fn abi_mismatch() -> AsrError {
    AsrError::new("native_abi_mismatch", "原生运行库版本或 ABI 不匹配。")
}

pub(crate) fn vulkan_load_failed() -> AsrError {
    AsrError::new(
        "vulkan_unavailable",
        "Vulkan 后端加载失败，请检查运行库和显卡驱动。",
    )
}

fn model_load_failed(device: &str) -> AsrError {
    let memory = if device == "CPU" {
        "内存。"
    } else {
        "显存。"
    };
    AsrError::new(
        "model_load_failed",
        format!("原生模型加载失败，请检查模型完整性和可用{memory}"),
    )
}

fn inference_failed() -> AsrError {
    AsrError::new(
        "inference_failed",
        "原生推理失败，请检查可用显存与音频窗口。",
    )
}

fn invalid_inference_text() -> AsrError {
    AsrError::new(
        "inference_failed",
        "原生推理返回的文本或语言不是有效的 UTF-8。",
    )
}
