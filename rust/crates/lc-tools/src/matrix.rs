use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{CliResult, args::Settings, runtime::PACKET};

const CASES: [(&str, &str, &str); 4] = [
    ("C1", "asr_zh.wav", "zh"),
    ("C2", "asr_ja.wav", "ja"),
    ("C3", "asr_en.wav", "en"),
    ("C4", "long-public-zh.wav", "zh"),
];
const SYNTHETIC: [&str; 7] = [
    "silence-3s.wav.fixture",
    "short-50ms.wav.fixture",
    "stereo-44100.wav.fixture",
    "pcm-u8.wav.fixture",
    "wavex.wav.fixture",
    "pcm-24-48000.wav.fixture",
    "tone.flac.fixture",
];
const MODES: [&str; 4] = ["M1", "M3", "M4", "M5"];
const M2_PACKETS: [usize; 4] = [1, 511, 4097, 16000];

#[derive(Clone)]
pub struct Scenario {
    pub case: &'static str,
    pub mode: String,
    pub language: String,
    pub source: PathBuf,
    pub input: String,
    pub packet: usize,
    prefix: String,
}

impl Scenario {
    pub fn new(
        case: &'static str,
        mode: &str,
        language: &str,
        source: Option<PathBuf>,
        packet: usize,
    ) -> CliResult<Self> {
        let (source, input, prefix) = if let Some((_, filename, _)) =
            CASES.iter().find(|item| item.0 == case)
        {
            if source.is_some() {
                return Err("--input is only supported for C5 and C6".into());
            }
            (samples()?.join(filename), (*filename).into(), case.into())
        } else {
            let source = source
                .ok_or("--input is required for C5 and C6")?
                .canonicalize()?;
            if case == "C5" {
                let relative = source.strip_prefix(samples()?.join("fleurs").canonicalize()?)?;
                if !source
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"))
                {
                    return Err("C5 requires a WAV file under LC_SAMPLES/fleurs".into());
                }
                let name = relative
                    .with_extension("")
                    .iter()
                    .map(|part| {
                        part.to_string_lossy()
                            .replace('%', "%25")
                            .replace('-', "%2D")
                    })
                    .collect::<Vec<_>>()
                    .join("--");
                let input = format!("fleurs/{}", slashes(relative));
                (source, input, format!("C5--{name}"))
            } else {
                let relative = source.strip_prefix(synthetic_dir()?.canonicalize()?)?;
                let filename = slashes(relative);
                let name = filename
                    .strip_suffix(".fixture")
                    .and_then(|name| name.rsplit_once('.'))
                    .filter(|_| SYNTHETIC.contains(&filename.as_str()))
                    .ok_or("C6 requires an original synthetic oracle fixture")?
                    .0;
                (
                    source,
                    format!("synthetic/{filename}"),
                    format!("C6--{name}"),
                )
            }
        };
        Ok(Self {
            case,
            mode: mode.into(),
            language: language.into(),
            source,
            input,
            prefix,
            packet,
        })
    }

    fn tag(&self) -> String {
        let tag = format!("{}__{}__{}", self.prefix, self.mode, self.language);
        if self.mode == "M2" {
            format!("{tag}__packet{}", self.packet)
        } else {
            tag
        }
    }

    fn baseline(&self) -> String {
        format!("{}__M1__{}", self.prefix, self.language)
    }

    fn expects_short(&self) -> bool {
        self.input == "synthetic/short-50ms.wav.fixture"
    }

    fn packet_meta(&self) -> Value {
        match self.mode.as_str() {
            "M4" => json!(lc_asr_core::SAMPLE_RATE),
            "M5" => Value::Null,
            _ => json!(self.packet),
        }
    }
}

fn slashes(path: &Path) -> String {
    path.iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn root() -> CliResult<PathBuf> {
    if let Some(path) = env::var_os("LC_REPO") {
        return Ok(PathBuf::from(path).canonicalize()?);
    }
    let current = env::current_dir()?;
    current
        .ancestors()
        .find(|path| path.join("rust/tools/oracle/compare_runs.py").is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| "run within the checkout or set LC_REPO".into())
}

fn samples() -> CliResult<PathBuf> {
    match env::var_os("LC_SAMPLES") {
        Some(path) => Ok(PathBuf::from(path).canonicalize()?),
        None => Ok(root()?.join("data/samples").canonicalize()?),
    }
}

fn synthetic_dir() -> CliResult<PathBuf> {
    Ok(root()?.join("rust/testdata/synthetic"))
}

fn fleurs_files(path: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fleurs_files(&entry.path(), files)?;
        } else if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "wav")
        {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn scenarios(filters: &[String]) -> CliResult<Vec<Scenario>> {
    let mut matrix = Vec::new();
    for (case, _, language) in CASES {
        let (modes, hints): (&[_], &[_]) = if case == "C4" {
            (&["M3", "M1", "M4", "M5"], &["zh"])
        } else {
            (&MODES, &["auto", language])
        };
        for mode in modes {
            for hint in hints {
                matrix.push(Scenario::new(case, mode, hint, None, PACKET)?);
            }
        }
    }
    if filters.iter().any(|filter| filter.starts_with("C5")) {
        let mut files = Vec::new();
        fleurs_files(&samples()?.join("fleurs"), &mut files)?;
        if files.is_empty() {
            return Err("C5 has no FLEURS input".into());
        }
        files.sort();
        for mode in MODES {
            for source in &files {
                matrix.push(Scenario::new(
                    "C5",
                    mode,
                    "auto",
                    Some(source.clone()),
                    PACKET,
                )?);
            }
        }
    }
    let synthetic = synthetic_dir()?;
    for mode in ["M3", "M5"] {
        for name in SYNTHETIC {
            matrix.push(Scenario::new(
                "C6",
                mode,
                "auto",
                Some(synthetic.join(name)),
                PACKET,
            )?);
        }
    }
    let mut m2 = Vec::new();
    for case in ["C1", "C3"] {
        for packet in M2_PACKETS {
            m2.push(Scenario::new(case, "M2", "auto", None, packet)?);
        }
    }
    let matches = |item: &Scenario| {
        filters.is_empty() || filters.iter().any(|filter| item.tag().contains(filter))
    };
    m2.retain(matches);
    matrix.retain(|item| matches(item) || m2.iter().any(|m2| m2.baseline() == item.tag()));
    matrix.extend(m2);
    if matrix.is_empty() {
        return Err("no scenarios matched --filter".into());
    }
    Ok(matrix)
}

pub fn no_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn dump_command(
    executable: &Path,
    settings: &Settings,
    scenario: &Scenario,
    record: &Path,
) -> Command {
    let mut command = Command::new(executable);
    no_window(&mut command)
        .args([
            "dump",
            "--case",
            scenario.case,
            "--mode",
            &scenario.mode,
            "--language",
            &scenario.language,
            "--device",
            &settings.device,
            "--threads",
            "4",
            "--models",
        ])
        .arg(&settings.models)
        .arg("--native-dir")
        .arg(&settings.native_dir)
        .arg("--ort-dll")
        .arg(&settings.ort_dll)
        .arg("--out")
        .arg(record);
    if matches!(scenario.case, "C5" | "C6") {
        command.arg("--input").arg(&scenario.source);
    }
    if scenario.mode == "M2" {
        command.arg("--packet").arg(scenario.packet.to_string());
    }
    command
}

fn record_state(record: &Path, scenario: &Scenario, settings: &Settings) -> Option<i32> {
    let input = BufReader::new(File::open(record).ok()?);
    let mut lines = input.lines();
    let meta: Value = serde_json::from_str(&lines.next()?.ok()?).ok()?;
    if meta["kind"] != "meta"
        || meta["case"] != scenario.case
        || meta["mode"] != scenario.mode
        || meta["language"] != scenario.language
        || meta["input"] != scenario.input
        || meta["device"] != settings.device
        || meta["threads"] != 4
        || meta["packet_samples"] != scenario.packet_meta()
        || !record.with_extension("f32").is_file()
    {
        return None;
    }
    let end: Value = serde_json::from_str(&lines.last()?.ok()?).ok()?;
    if end["kind"] != "end" {
        return None;
    }
    match (
        scenario.expects_short(),
        end["ok"].as_bool(),
        end["error_code"].as_str(),
    ) {
        (false, Some(true), None) => Some(0),
        (true, Some(false), Some("audio_too_short")) => Some(1),
        _ => None,
    }
}

struct Matrix<'a> {
    settings: &'a Settings,
    repository: PathBuf,
    destination: PathBuf,
    logs: PathBuf,
    executable: PathBuf,
}

impl Matrix<'_> {
    fn compare(
        &self,
        baseline: &Path,
        record: &Path,
        name: &str,
        m2: bool,
    ) -> CliResult<(String, Value)> {
        if !baseline.is_file() {
            return Ok(("missing_baseline".into(), json!({ "baseline": baseline })));
        }
        if !record.is_file() {
            return Ok(("missing_record".into(), Value::Null));
        }
        if baseline.canonicalize()? == record.canonicalize()? {
            return Err("cannot compare a matrix record with itself".into());
        }
        let mut command = Command::new("uv");
        no_window(&mut command)
            .current_dir(&self.repository)
            .args([
                "run",
                "--project",
                "apps/desktop-backend",
                "--no-sync",
                "python",
                "rust/tools/oracle/compare_runs.py",
            ])
            .arg(baseline)
            .arg(record)
            .env("PYTHONUTF8", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1");
        if env::var_os("UV_CACHE_DIR").is_none() {
            command.env("UV_CACHE_DIR", env::temp_dir().join("uv-lc-tools"));
        }
        if m2 {
            command.args(["--ignore-meta", "mode,packet_samples", "--require-nonempty"]);
        }
        let output = command.output()?;
        let log = self.logs.join(format!("{name}.compare.log"));
        let mut bytes = output.stdout;
        let comparison = String::from_utf8_lossy(&bytes)
            .lines()
            .last()
            .and_then(|line| serde_json::from_str::<Value>(line).ok());
        bytes.extend_from_slice(&output.stderr);
        fs::write(log, bytes)?;
        let Some(comparison) = comparison.filter(|_| matches!(output.status.code(), Some(0 | 1)))
        else {
            return Ok((
                "compare_failed".into(),
                json!({ "exit_code": output.status.code() }),
            ));
        };
        let status = if comparison["match"] == true {
            if comparison["exact_match"] == true && comparison["pcm_identity"] == "bitwise_equal" {
                "exact_match"
            } else if m2 {
                "unexplained"
            } else {
                "within_tolerance"
            }
        } else if !m2 && comparison["first_difference"]["classification"] == "explainable_flip" {
            "explainable_flip"
        } else {
            "unexplained"
        };
        Ok((status.into(), comparison))
    }

    fn execute(&self, scenario: &Scenario) -> CliResult<Value> {
        let name = scenario.tag();
        let record = self.destination.join(format!("{name}.jsonl"));
        let begin = Instant::now();
        let log = File::create(self.logs.join(format!("{name}.log")))?;
        let before = fs::metadata(&record).and_then(|file| file.modified()).ok();
        let exit = dump_command(&self.executable, self.settings, scenario, &record)
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .status()?
            .code();
        if fs::metadata(&record).and_then(|file| file.modified()).ok() == before {
            return Ok(json!({
                "record": format!("{name}.jsonl"), "status": "missing_new_record", "exit_code": exit,
                "seconds": begin.elapsed().as_secs_f64(),
            }));
        }
        let seconds = begin.elapsed().as_secs_f64();
        let m2 = scenario.mode == "M2";
        let baseline = if m2 {
            self.destination
                .join(format!("{}.jsonl", scenario.baseline()))
        } else {
            self.repository
                .join("work/rust/oracle/runs")
                .join(&self.settings.device)
                .join(format!("{name}.jsonl"))
        };
        let (mut status, comparison) = self.compare(&baseline, &record, &name, m2)?;
        if exit.is_none() || record_state(&record, scenario, self.settings) != exit {
            status = "dump_failed".into();
        }
        Ok(json!({
            "record": format!("{name}.jsonl"), "status": status, "exit_code": exit,
            "seconds": seconds, "expected_error": scenario.expects_short(),
            "comparison": comparison,
        }))
    }

    fn summary(&self, results: &[Value], budget: Duration, started: Instant) -> CliResult<()> {
        use std::fmt::Write as _;
        let mut totals = std::collections::BTreeMap::new();
        let mut markdown = String::from("# Rust CPU/Vulkan 对照矩阵\n\n");
        writeln!(
            markdown,
            "设备 `{}`，{} 线程。\n",
            self.settings.device, self.settings.threads
        )?;
        markdown.push_str(
            "| 记录 | 判定 | 推理进程耗时（秒） | 首处差异 |\n| --- | --- | ---: | --- |\n",
        );
        for result in results {
            let status = result["status"].as_str().unwrap();
            *totals.entry(status).or_insert(0) += 1;
            let difference = &result["comparison"]["first_difference"];
            let first = if let Some(line) = difference["line"].as_u64() {
                format!(
                    "第 {line} 行，{}",
                    difference["kind"].as_str().unwrap_or("")
                )
            } else {
                String::new()
            };
            let seconds = result["seconds"]
                .as_f64()
                .map(|value| format!("{value:.2}"))
                .unwrap_or_default();
            writeln!(
                markdown,
                "| {} | {status} | {seconds} | {first} |",
                result["record"].as_str().unwrap_or("")
            )?;
        }
        let json = serde_json::to_vec_pretty(&json!({
            "device": self.settings.device, "threads": self.settings.threads,
            "elapsed_seconds": started.elapsed().as_secs_f64(), "m2_budget_seconds": budget.as_secs(),
            "counts": totals, "runs": results,
        }))?;
        for (name, data) in [("summary.md", markdown.as_bytes()), ("summary.json", &json)] {
            let pending = self.destination.join(format!("{name}.tmp"));
            fs::write(&pending, data)?;
            fs::rename(&pending, self.destination.join(name))?;
        }
        Ok(())
    }
}

fn ensure_separate_output(destination: &Path, repository: &Path) -> CliResult<()> {
    let baselines = repository.join("work/rust/oracle/runs");
    if baselines.exists() {
        let root = baselines.canonicalize()?;
        if destination.starts_with(&root) || root.starts_with(destination) {
            return Err("matrix output must be separate from Python baselines".into());
        }
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.is_dir() && destination.starts_with(path.canonicalize()?) {
                return Err("matrix output aliases a Python baseline".into());
            }
        }
    }
    for child in ["logs", "features"] {
        let path = destination.join(child);
        if path.exists() && path.canonicalize()?.parent() != Some(destination) {
            return Err("matrix output subdirectory must not redirect writes".into());
        }
    }
    Ok(())
}

pub fn run(
    settings: &Settings,
    filters: &[String],
    out: &Path,
    budget: Duration,
) -> CliResult<bool> {
    let scenarios = scenarios(filters)?;
    fs::create_dir_all(out)?;
    let destination = out.canonicalize()?;
    let repository = root()?;
    ensure_separate_output(&destination, &repository)?;
    let logs = destination.join("logs");
    fs::create_dir_all(&logs)?;
    let matrix = Matrix {
        settings,
        repository,
        destination,
        logs,
        executable: env::current_exe()?,
    };
    let started = Instant::now();
    let mut m2_started = None;
    let mut results = Vec::new();
    for scenario in scenarios {
        let name = scenario.tag();
        let over_budget = scenario.mode == "M2"
            && m2_started.get_or_insert_with(Instant::now).elapsed() >= budget;
        let mut result = if over_budget {
            json!({ "record": format!("{name}.jsonl"), "status": "deferred_budget" })
        } else {
            matrix.execute(&scenario).unwrap_or_else(|error| json!({
                "record": format!("{name}.jsonl"), "status": "run_error", "error": error.to_string(),
            }))
        };
        result["case"] = scenario.case.into();
        result["mode"] = scenario.mode.into();
        result["language"] = scenario.language.into();
        result["input"] = scenario.input.into();
        eprintln!("{name} {}", result["status"].as_str().unwrap());
        results.push(result);
        matrix.summary(&results, budget, started)?;
    }
    Ok(results.iter().all(|row| {
        matches!(
            row["status"].as_str(),
            Some("exact_match" | "within_tolerance" | "explainable_flip")
        )
    }))
}
