use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::Duration;

use crate::{CliResult, matrix::Scenario};

const HELP: &str = "lc transcribe <file> [--language auto|zh|ja|en] [--mode stream|file]
lc dump --case C1..C6 --mode M1..M5 --language auto|zh|ja|en [--input file] [--packet N] --out <jsonl>
lc matrix --out-dir <directory> [--filter <name fragment>] [--m2-budget-seconds N]
lc measure --case C1|C4
lc fleurs --out-dir <directory> [--corpus <corpus.json>]

Common options:
  --models <directory>      Defaults to LC_MODELS
  --native-dir <directory>  Defaults to LC_NATIVE_DIR
  --ort-dll <absolute path>  Defaults to LC_ORT_DLL (unused by fleurs)
  --device cpu|vulkan|VulkanN  (default: cpu)
  --threads N  (matrix uses 4)

C5/C6 dumps require --input. M2 dumps require --packet.
Matrix filters match record names. Repeat --filter to select multiple fragments.
Use --filter C5 to include FLEURS.
The default M2 budget is 600 seconds, measured from the start of the first M2 case.";

#[derive(Clone)]
pub struct Settings {
    pub models: PathBuf,
    pub native_dir: PathBuf,
    pub ort_dll: PathBuf,
    pub device: String,
    pub threads: i32,
}

pub enum Action {
    Transcribe {
        input: PathBuf,
        language: String,
        file: bool,
    },
    Dump {
        scenario: Scenario,
        out: PathBuf,
    },
    Matrix {
        filter: Vec<String>,
        out: PathBuf,
        m2_budget: Duration,
    },
    Measure {
        case: &'static str,
    },
    Fleurs {
        corpus: Option<PathBuf>,
        out: PathBuf,
    },
}

pub fn parse() -> CliResult<Option<(Settings, Action)>> {
    let mut input = env::args_os().skip(1);
    let Some(command) = input.next() else {
        println!("{HELP}");
        return Ok(None);
    };
    let tail: Vec<_> = input.collect();
    if matches!(command.to_str(), Some("help" | "--help" | "-h"))
        || tail.iter().any(|arg| arg == "--help" || arg == "-h")
    {
        println!("{HELP}");
        return Ok(None);
    }
    let mut options = Options::new(tail)?;
    let device = options.text_or("--device", "cpu")?;
    if !matches!(device.as_str(), "cpu" | "vulkan")
        && !device
            .strip_prefix("Vulkan")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("--device must be cpu, vulkan or VulkanN".into());
    }
    let threads = match options.take("--threads") {
        Some(value) => positive(&value, "--threads")?,
        None if command == "matrix" => 4,
        None if device == "cpu" => cpu_threads(),
        None => 4,
    };
    let ort_dll = if command == "fleurs" {
        options.take("--ort-dll").map(PathBuf::from)
    } else {
        Some(options.path_env("--ort-dll", "LC_ORT_DLL")?)
    };
    if ort_dll.as_ref().is_some_and(|path| !path.is_absolute()) {
        return Err("--ort-dll requires an absolute path".into());
    }
    let settings = Settings {
        models: options.path_env("--models", "LC_MODELS")?,
        native_dir: options.path_env("--native-dir", "LC_NATIVE_DIR")?,
        ort_dll: ort_dll.unwrap_or_default(),
        threads,
        device,
    };
    let action = match command.to_str() {
        Some("transcribe") => Action::Transcribe {
            input: options
                .positional
                .take()
                .ok_or("transcribe requires a file")?
                .into(),
            language: options.language(false)?,
            file: options.choice("--mode", Some("stream"), &["stream", "file"])? == "file",
        },
        Some("dump") => {
            let case = options.case()?;
            let mode = options.choice("--mode", None, &["M1", "M2", "M3", "M4", "M5"])?;
            let language = options.language(true)?;
            let packet = match (mode.as_str(), options.take("--packet")) {
                ("M2", Some(value)) => positive(&value, "--packet")?,
                ("M2", None) => return Err("M2 requires --packet".into()),
                (_, Some(_)) => return Err("--packet is only supported for M2".into()),
                _ => crate::runtime::PACKET,
            };
            let scenario = Scenario::new(
                case,
                &mode,
                &language,
                options.take("--input").map(PathBuf::from),
                packet,
            )?;
            let out = options.path("--out")?;
            if out
                .extension()
                .is_none_or(|extension| !extension.eq_ignore_ascii_case("jsonl"))
            {
                return Err("--out requires a .jsonl filename".into());
            }
            Action::Dump { scenario, out }
        }
        Some("matrix") => {
            if settings.threads != 4 {
                return Err("matrix requires --threads 4".into());
            }
            let budget = options.text_or("--m2-budget-seconds", "600")?;
            let seconds: u64 = positive(OsStr::new(&budget), "--m2-budget-seconds")?;
            Action::Matrix {
                filter: std::mem::take(&mut options.filters),
                out: options.path("--out-dir")?,
                m2_budget: Duration::from_secs(seconds),
            }
        }
        Some("measure") => {
            let case = options.case()?;
            if !matches!(case, "C1" | "C4") {
                return Err("measure requires C1 or C4".into());
            }
            Action::Measure { case }
        }
        Some("fleurs") => Action::Fleurs {
            corpus: options.take("--corpus").map(PathBuf::from),
            out: options.path("--out-dir")?,
        },
        _ => return Err(format!("unknown command {:?}; use lc --help", command).into()),
    };
    if let Some((unknown, _)) = options.flags.first_key_value() {
        return Err(format!("unexpected option {unknown}").into());
    }
    if options.positional.is_some() || !options.filters.is_empty() {
        return Err("unexpected positional argument or --filter".into());
    }
    Ok(Some((settings, action)))
}

fn cpu_threads() -> i32 {
    #[cfg(windows)]
    let cpus = {
        use windows_sys::Win32::System::Threading::{
            ALL_PROCESSOR_GROUPS, GetActiveProcessorCount,
        };
        // SAFETY: ALL_PROCESSOR_GROUPS is the documented selector for the system-wide count.
        unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) as usize }
    };
    #[cfg(not(windows))]
    let cpus = std::thread::available_parallelism().map_or(4, usize::from);
    (cpus / 2).clamp(4, 8) as i32
}

fn positive<T: std::str::FromStr + Ord + Default>(value: &OsStr, flag: &str) -> CliResult<T> {
    value
        .to_str()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > T::default())
        .ok_or_else(|| format!("{flag} requires a positive integer").into())
}

struct Options {
    positional: Option<OsString>,
    flags: BTreeMap<String, OsString>,
    filters: Vec<String>,
}

impl Options {
    fn new(args: Vec<OsString>) -> CliResult<Self> {
        let mut options = Self {
            positional: None,
            flags: BTreeMap::new(),
            filters: Vec::new(),
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let Some(flag) = arg.to_str().filter(|text| text.starts_with("--")) else {
                if options.positional.replace(arg).is_some() {
                    return Err("unexpected second positional argument".into());
                }
                continue;
            };
            let value = args
                .next()
                .filter(|value| !value.to_string_lossy().starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))?;
            if flag == "--filter" {
                options
                    .filters
                    .push(value.into_string().map_err(|_| "invalid --filter")?);
            } else if options.flags.insert(flag.into(), value).is_some() {
                return Err(format!("duplicate option {flag}").into());
            }
        }
        Ok(options)
    }

    fn take(&mut self, flag: &str) -> Option<OsString> {
        self.flags.remove(flag)
    }

    fn text_or(&mut self, flag: &str, default: &str) -> CliResult<String> {
        self.take(flag).map_or_else(
            || Ok(default.into()),
            |value| {
                value
                    .into_string()
                    .map_err(|_| format!("invalid {flag}").into())
            },
        )
    }

    fn path(&mut self, flag: &str) -> CliResult<PathBuf> {
        self.take(flag)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| format!("missing {flag}").into())
    }

    fn path_env(&mut self, flag: &str, variable: &str) -> CliResult<PathBuf> {
        self.take(flag)
            .or_else(|| env::var_os(variable))
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| format!("provide {flag} or set {variable}").into())
    }

    fn choice(&mut self, flag: &str, default: Option<&str>, choices: &[&str]) -> CliResult<String> {
        let value = self.text_or(flag, default.unwrap_or(""))?;
        if !choices.contains(&value.as_str()) {
            return Err(format!("{flag} requires one of {}", choices.join(", ")).into());
        }
        Ok(value)
    }

    fn language(&mut self, required: bool) -> CliResult<String> {
        self.choice(
            "--language",
            (!required).then_some("auto"),
            &["auto", "zh", "ja", "en"],
        )
    }

    fn case(&mut self) -> CliResult<&'static str> {
        let cases = ["C1", "C2", "C3", "C4", "C5", "C6"];
        let case = self.choice("--case", None, &cases)?;
        Ok(cases.into_iter().find(|&item| item == case).unwrap())
    }
}
