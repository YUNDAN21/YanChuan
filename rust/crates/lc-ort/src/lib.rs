//! Explicit, process-wide ONNX Runtime loading and CPU inference.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use lc_asr_core::{AsrError, Result};
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionInputValue};
use ort::value::TensorRef;

pub const DEFAULT_CPU_THREADS: usize = 1;
pub const CPU_PROVIDER: &str = "CPUExecutionProvider";

/// A borrowed, contiguous, row-major input. An empty shape denotes a scalar.
#[derive(Debug, Clone, Copy)]
pub enum Tensor<'a> {
    F32 { shape: &'a [usize], data: &'a [f32] },
    I64 { shape: &'a [usize], data: &'a [i64] },
}

/// Runs an endpoint model with named inputs and returns float32 outputs in model order.
pub trait InferenceSession: Send + Sync {
    fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>>;
    fn providers(&self) -> &[&str];
}

struct Runtime {
    path: PathBuf,
    environment: Option<Environment>,
}

static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);

/// Suppress Windows DLL and process error dialogs for unattended use.
pub fn suppress_error_dialogs() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
        };

        // SAFETY: These flags are valid for SetErrorMode and require no pointers.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        }
    }
}

/// Load ONNX Runtime from an absolute path and keep it initialized for the process lifetime.
pub fn initialize(dll_path: impl AsRef<Path>) -> Result<()> {
    environment(dll_path.as_ref()).map(|_| ())
}

fn environment(dll_path: &Path) -> Result<Environment> {
    if !dll_path.is_absolute() {
        return Err(AsrError::new(
            "invalid_options",
            "ONNX Runtime DLL 必须使用完整路径。",
        ));
    }
    let path = fs::canonicalize(dll_path).unwrap_or_else(|_| dll_path.to_owned());
    let mut slot = RUNTIME.lock().unwrap();
    if let Some(runtime) = slot.as_ref() {
        if runtime.path != path {
            return Err(AsrError::new(
                "invalid_options",
                format!(
                    "ONNX Runtime 已从 {} 初始化，无法改用 {}。",
                    runtime.path.display(),
                    dll_path.display()
                ),
            ));
        }
        if let Some(environment) = &runtime.environment {
            return Ok(environment.clone());
        }
    }

    ffi_boundary(
        "endpoint_model_load_failed",
        "ONNX Runtime 初始化失败。",
        || {
            let builder = if slot.is_some() {
                ort::init()
            } else {
                suppress_error_dialogs();
                let builder = ort::init_from(&path).map_err(|_| {
                    AsrError::new("dependency_missing", "请安装 livecaptions-asr[endpoint]。")
                })?;
                // The DLL is already resident even if environment creation fails.
                *slot = Some(Runtime {
                    path,
                    environment: None,
                });
                builder
            };
            let environment = builder.build().map_err(model_load_error)?;
            slot.as_mut().unwrap().environment = Some(environment.clone());
            Ok(environment)
        },
    )
}

pub struct CpuSession {
    session: Mutex<Session>,
}

impl CpuSession {
    /// Check whether the model declares all the required inputs. Other inputs are allowed.
    pub fn has_inputs(&self, required: &[&str]) -> bool {
        let session = self.session.lock().unwrap();
        required
            .iter()
            .all(|name| session.inputs().iter().any(|input| input.name() == *name))
    }
}

/// Load a local endpoint model with the same CPU session options as Python.
pub fn cpu_session(
    model_path: impl AsRef<Path>,
    dll_path: impl AsRef<Path>,
    threads: usize,
) -> Result<CpuSession> {
    if threads == 0 || threads > i32::MAX as usize {
        return Err(AsrError::new(
            "invalid_options",
            "CPU 推理线程数必须是正整数。",
        ));
    }
    let model_path = model_path.as_ref();
    if !model_path.is_file() {
        let path: PathBuf = model_path
            .components()
            .filter(|part| *part != Component::CurDir)
            .collect();
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &path
        };
        return Err(AsrError::new(
            "endpoint_model_missing",
            format!("检测模型不存在：{}", path.display()),
        ));
    }
    let environment = environment(dll_path.as_ref())?;
    ffi_boundary(
        "endpoint_model_load_failed",
        "ONNX 模型加载失败。",
        || {
            let mut builder = Session::builder(&environment)
                .map_err(model_load_error)?
                .with_execution_providers([ort::ep::CPU::default()
                    .with_arena_allocator(true)
                    .build()
                    .error_on_failure()])
                .map_err(model_load_error)?
                .with_intra_threads(threads)
                .map_err(model_load_error)?
                .with_inter_threads(1)
                .map_err(model_load_error)?
                .with_parallel_execution(false)
                .map_err(model_load_error)?
                .with_optimization_level(GraphOptimizationLevel::All)
                .map_err(model_load_error)?
                .with_intra_op_spinning(false)
                .map_err(model_load_error)?
                .with_inter_op_spinning(false)
                .map_err(model_load_error)?;
            let session = builder
                .commit_from_file(model_path)
                .map_err(model_load_error)?;
            Ok(CpuSession {
                session: Mutex::new(session),
            })
        },
    )
}

impl InferenceSession for CpuSession {
    fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>> {
        let mut session = self.session.lock().unwrap();
        ffi_boundary("inference_failed", "ONNX 推理失败。", || {
            let inputs: Vec<(&str, SessionInputValue<'_>)> = inputs
                .iter()
                .map(|&(name, tensor)| {
                    let input = match tensor {
                        Tensor::F32 { shape, data } => {
                            TensorRef::from_array_view((shape, data)).map(SessionInputValue::from)
                        }
                        Tensor::I64 { shape, data } => {
                            TensorRef::from_array_view((shape, data)).map(SessionInputValue::from)
                        }
                    }
                    .map_err(|error| ort_error("inference_failed", error))?;
                    Ok((name, input))
                })
                .collect::<Result<_>>()?;
            let outputs = session
                .run(inputs)
                .map_err(|error| ort_error("inference_failed", error))?;
            outputs
                .values()
                .map(|output| {
                    output
                        .try_extract_tensor::<f32>()
                        .map(|(_, data)| data.to_vec())
                        .map_err(|error| ort_error("inference_failed", error))
                })
                .collect()
        })
    }

    fn providers(&self) -> &[&str] {
        &[CPU_PROVIDER]
    }
}

fn model_load_error(error: impl std::fmt::Display) -> AsrError {
    ort_error("endpoint_model_load_failed", error)
}

fn ort_error(code: &str, error: impl std::fmt::Display) -> AsrError {
    AsrError::new(code, error.to_string())
}

fn ffi_boundary<T>(code: &str, message: &str, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(operation)).unwrap_or_else(|_| Err(AsrError::new(code, message)))
}
