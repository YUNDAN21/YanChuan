use std::env;
use std::ffi::OsString;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(windows)]
use lc_backend::verification::FilePcm;
#[cfg(windows)]
use lc_service::runtime::{PcmCaptureFactory, verification_decoder};
#[cfg(windows)]
use lc_service::{DesktopService, DesktopServiceOptions};
use lc_service::{EventObserver, Result, ServiceError, ServiceFacade};

mod diagnostics;
#[cfg(windows)]
mod stdio;

const USAGE: &str = "\
usage: yanchuan-backend [-h] --root ROOT [--native-library NATIVE_LIBRARY]
                        [--ort-library ORT_LIBRARY] [--device DEVICE]
                        [--verify-pcm VERIFY_PCM]

options:
  -h, --help            show this help message and exit
  --root ROOT
  --native-library NATIVE_LIBRARY
                        Override the bundled native runtime DLL
  --ort-library ORT_LIBRARY
                        Override the bundled ONNX Runtime DLL
  --device DEVICE       Override saved device: vulkan, VulkanN or cpu
  --verify-pcm VERIFY_PCM
                        Silent verification input; never opens devices";

#[derive(Debug, Default, PartialEq, Eq)]
struct BackendOptions {
    root: PathBuf,
    native_library: Option<PathBuf>,
    ort_library: Option<PathBuf>,
    device: Option<String>,
    verify_pcm: Option<PathBuf>,
}

fn main() -> ExitCode {
    harden_process();
    run(env::args_os().skip(1), desktop_service)
}

#[cfg(windows)]
fn desktop_service(
    options: BackendOptions,
    observer: Arc<EventObserver>,
) -> Result<Arc<dyn ServiceFacade>> {
    Ok(Arc::new(
        DesktopService::builder(options.into_service_options()?)
            .observer(Some(observer))
            .build()?,
    ))
}

#[cfg(not(windows))]
fn desktop_service(
    _options: BackendOptions,
    _observer: Arc<EventObserver>,
) -> Result<Arc<dyn ServiceFacade>> {
    Err(ServiceError::request_failed("桌面后台仅支持 Windows"))
}

fn harden_process() {
    #[cfg(windows)]
    stdio::suppress_error_dialogs();
    std::panic::set_hook(Box::new(|_| diagnostics::error("Backend panic")));
}

fn run(
    args: impl IntoIterator<Item = OsString>,
    factory: impl FnOnce(BackendOptions, Arc<EventObserver>) -> Result<Arc<dyn ServiceFacade>>,
) -> ExitCode {
    let mut options = match parse_args(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            let _ = writeln!(io::stdout().lock(), "{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "{USAGE}\nyanchuan-backend: error: {error}"
            );
            return ExitCode::from(2);
        }
    };
    #[cfg(windows)]
    let output = match stdio::protocol_output() {
        Ok(output) => output,
        Err(_) => {
            diagnostics::error("Unable to isolate protocol output");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(not(windows))]
    let output = io::stdout();

    if let Err(error) = options.resolve_paths() {
        diagnostics::error(&format!("{}: {}", error.code, error.message));
        return ExitCode::FAILURE;
    }
    let result = lc_backend::serve(BufReader::new(io::stdin()), output, |observer| {
        factory(options, observer)
    });
    if result.is_err() {
        // Startup may fail before any facade exists to redact credentials.
        diagnostics::error("后台启动或协议处理失败");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

impl BackendOptions {
    #[cfg(windows)]
    fn into_service_options(self) -> Result<DesktopServiceOptions> {
        let capture = self
            .verify_pcm
            .as_deref()
            .map(|source| -> Result<Arc<PcmCaptureFactory>> {
                let pcm = FilePcm::decode(source, &verification_decoder())?;
                Ok(Arc::new(move |recording| Ok(pcm.capture(recording))))
            })
            .transpose()?;
        Ok(DesktopServiceOptions {
            root: self.root,
            native_library: self.native_library,
            ort_library: self.ort_library.expect("resolved ORT path"),
            device: self.device,
            capture,
        })
    }

    fn resolve_paths(&mut self) -> Result<()> {
        let absolute = |path: &Path| {
            std::path::absolute(path)
                .map_err(|_| ServiceError::new("path_invalid", "无法解析后台路径"))
        };
        let root = absolute(&self.root)?;
        self.root =
            root.canonicalize().map_or(root, |path| {
                match lc_meetings::path::path_to_string(&path) {
                    Some(text) => PathBuf::from(text.as_ref()),
                    None => path,
                }
            });
        self.native_library = self.native_library.as_deref().map(absolute).transpose()?;
        self.ort_library = Some(resolve_ort_library(
            self.ort_library.as_deref(),
            env::var_os("LC_ORT_DLL").as_deref().map(Path::new),
            || env::current_exe().map(|exe| exe.with_file_name("onnxruntime.dll")),
        )?);
        Ok(())
    }
}

fn resolve_ort_library(
    explicit: Option<&Path>,
    environment: Option<&Path>,
    adjacent: impl FnOnce() -> io::Result<PathBuf>,
) -> Result<PathBuf> {
    let missing = || ServiceError::new("dependency_missing", "找不到 ONNX Runtime DLL。");
    let candidate = match explicit.or(environment.filter(|path| !path.as_os_str().is_empty())) {
        Some(path) => path.to_path_buf(),
        None => adjacent().map_err(|_| missing())?,
    };
    // Only endpoint inspection and realtime segmentation need the DLL.
    std::path::absolute(&candidate).map_err(|_| missing())
}

fn parse_args(
    args: impl IntoIterator<Item = OsString>,
) -> std::result::Result<Option<BackendOptions>, String> {
    let mut args = args.into_iter().peekable();
    let mut options = BackendOptions::default();
    let mut root = None;
    while let Some(argument) = args.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(None);
        }
        let (flag, inline) = match argument.to_str().and_then(|arg| arg.split_once('=')) {
            Some((flag, value)) => (flag, Some(OsString::from(value))),
            None => (argument.to_str().unwrap_or(""), None),
        };
        let flag = resolve_flag(flag)?;
        if flag == "--help" {
            return if inline.is_some() {
                Err("argument -h/--help: ignored explicit argument".into())
            } else {
                Ok(None)
            };
        }
        let value = if let Some(value) = inline {
            value
        } else {
            if args.peek().is_none_or(|value| {
                let value = value.to_string_lossy();
                value.len() > 1 && value.starts_with('-') && value.parse::<f64>().is_err()
            }) {
                return Err(format!("argument {flag}: expected one argument"));
            }
            args.next().expect("argument value")
        };
        match flag {
            "--root" => root = Some(path_argument(value)),
            "--native-library" => options.native_library = Some(path_argument(value)),
            "--ort-library" => options.ort_library = Some(path_argument(value)),
            "--device" => {
                options.device = Some(
                    value
                        .into_string()
                        .map_err(|_| "设备参数不是有效的 UTF-8")?,
                )
            }
            "--verify-pcm" => options.verify_pcm = Some(path_argument(value)),
            _ => unreachable!("known argument"),
        }
    }
    options.root = root.ok_or("the following arguments are required: --root")?;
    Ok(Some(options))
}

fn resolve_flag(flag: &str) -> std::result::Result<&'static str, &'static str> {
    const FLAGS: &[&str] = &[
        "--help",
        "--root",
        "--native-library",
        "--ort-library",
        "--device",
        "--verify-pcm",
    ];
    if !flag.starts_with("--") || flag.len() <= 2 {
        return Err("无法识别的参数");
    }
    // argparse accepts an unambiguous prefix of a long option.
    let mut matches = FLAGS
        .iter()
        .copied()
        .filter(|option| option.starts_with(flag));
    let option = matches.next().ok_or("无法识别的参数")?;
    if matches.next().is_some() {
        return Err("参数缩写有歧义");
    }
    Ok(option)
}

fn path_argument(value: OsString) -> PathBuf {
    if value.is_empty() {
        PathBuf::from(".")
    } else {
        value.into()
    }
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
