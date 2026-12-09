#![cfg(windows)]

use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use lc_asr_core::{AudioData, EngineState, RecognitionEngine, normalize_language};
use lc_asr_native::{
    NativeBinding, NativeQwenEngine, NativeQwenOptions, RUNTIME_VERSION, suppress_error_dialogs,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const ORACLE: &str = include_str!("fixtures/cpu-m5.tsv");
const CASE_INDEX: &str = "LC_A1_ORACLE_INDEX";

fn real_models_enabled() -> bool {
    env::var("LC_REAL_MODELS").as_deref() == Ok("1")
}

fn options() -> NativeQwenOptions {
    let models = PathBuf::from(env::var_os("LC_MODELS").expect("source work/rust/env.ps1"));
    let runtime = PathBuf::from(env::var_os("LC_NATIVE_DIR").expect("source work/rust/env.ps1"));
    let mut options = NativeQwenOptions::new(
        models.join("native/qwen3-asr-0.6b-q8_0.gguf"),
        runtime.join("crispasr.dll"),
    );
    options.device = env::var("LC_DEVICE").unwrap_or_else(|_| "cpu".into());
    options.threads = 4;
    options
}

#[test]
#[ignore = "requires LC_REAL_MODELS=1 and the installed CrispASR runtime"]
fn real_dll_abi_and_registered_devices() {
    suppress_error_dialogs();
    if !real_models_enabled() {
        return;
    }
    let options = options();
    let binding = NativeBinding::load(&options.library_path).expect("pinned ABI");
    let session = binding.open(&options).expect("open real Qwen session");
    let devices = binding.devices().expect("GGML device enumeration");
    assert!(
        devices
            .iter()
            .any(|device| device.name.eq_ignore_ascii_case(session.device()))
    );
    println!(
        "ABI: {RUNTIME_VERSION}, 48-byte OpenParams, session device: {}. GGML devices: {devices:?}",
        session.device()
    );
}

#[test]
#[ignore = "requires LC_REAL_MODELS=1, the installed CrispASR runtime and O's decoded PCM"]
fn real_dll_load_warmup_and_oracle_transcription() {
    suppress_error_dialogs();
    if !real_models_enabled() {
        return;
    }
    if let Ok(index) = env::var(CASE_INDEX) {
        run_oracle_case(index.parse().unwrap());
        return;
    }

    // Python generated each M5 record in a fresh process. Give each Rust
    // comparison the same load and warmup history.
    let test_binary = env::current_exe().unwrap();
    for (index, line) in ORACLE.lines().enumerate() {
        let output = Command::new(&test_binary)
            .args([
                "--ignored",
                "--exact",
                "real_dll_load_warmup_and_oracle_transcription",
                "--nocapture",
            ])
            .env(CASE_INDEX, index.to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .expect("launch real-DLL case");
        let case = line.split('\t').next().unwrap();
        assert!(
            output.status.success(),
            "{case} failed ({})\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }
}

fn run_oracle_case(index: usize) {
    let line = ORACLE.lines().nth(index).expect("reference case");
    let fields: Vec<_> = line.splitn(6, '\t').collect();
    let [case, input, mode, samples, language, text] = fields.as_slice() else {
        panic!("invalid CPU M5 fixture row: {line}");
    };
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let pcm_path = repo
        .join("work/rust/oracle/decode")
        .join(format!("{input}.f32"));
    let pcm = fs::read(&pcm_path).unwrap_or_else(|error| panic!("{}: {error}", pcm_path.display()));
    assert_eq!(
        pcm.len(),
        samples.parse::<usize>().unwrap() * size_of::<f32>()
    );
    let audio = AudioData::from_pcm16k(
        pcm.as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect::<Vec<_>>(),
        None,
    )
    .unwrap();

    let engine = NativeQwenEngine::new(options()).unwrap();
    engine.load().unwrap();
    engine.warmup().unwrap();
    let hint = normalize_language(Some(mode)).unwrap();
    let result = engine.recognize(&audio, hint, "").unwrap();
    assert_eq!(result.text, *text, "{case} {mode}: text");
    assert_eq!(result.language, *language, "{case} {mode}: language");

    engine.load().unwrap();
    let status = engine.status();
    assert_eq!(status.load_count, 1);
    assert_eq!(status.state, EngineState::Ready);
    assert_eq!(status.runtime_version.as_deref(), Some(RUNTIME_VERSION));
    engine.close().unwrap();
    assert_eq!(engine.status().state, EngineState::Unloaded);
    if index == 0 {
        engine.load().unwrap();
        assert_eq!(engine.status().load_count, 2);
        engine.close().unwrap();
    }
    println!("{case} M5 {mode}: matched {samples} samples, {language}");
}
