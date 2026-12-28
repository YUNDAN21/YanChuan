mod support;

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use lc_asr_core::{AudioData, EngineState, RecognitionEngine, StartupState};
use lc_asr_native::native_binding::OpenParams;
use lc_asr_native::{
    NativeBinding, NativeQwenEngine, NativeQwenOptions, RUNTIME_VERSION, inspect_qwen_gguf,
};
use parking_lot::Mutex;

use support::test_dir::TestDir;
use support::{
    Call, DISCRETE, FUNCTIONS, INTEGRATED, RESULT, SECOND_DISCRETE, SESSION, STATE, TENTH_DISCRETE,
    binding, setup, vulkan_registry,
};

const MODEL_TENSORS: [&str; 3] = ["audio.mel_filters", "audio.mel_window", "token_embd.weight"];

fn string(data: &mut Vec<u8>, value: &str) {
    data.extend_from_slice(&(value.len() as u64).to_le_bytes());
    data.extend_from_slice(value.as_bytes());
}

fn fixture_gguf(
    architecture: &str,
    file_type: u32,
    dimension: u32,
    alignment: Option<u32>,
    tensors: &[(&str, &[u64], u32, u64)],
) -> Vec<u8> {
    let mut data = b"GGUF".to_vec();
    data.extend_from_slice(&3_u32.to_le_bytes());
    data.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    data.extend_from_slice(&(3_u64 + u64::from(alignment.is_some())).to_le_bytes());
    string(&mut data, "general.architecture");
    data.extend_from_slice(&8_u32.to_le_bytes());
    string(&mut data, architecture);
    for (key, value) in [
        ("general.file_type", file_type),
        ("qwen3asr.llm.d_model", dimension),
    ]
    .into_iter()
    .chain(alignment.map(|value| ("general.alignment", value)))
    {
        string(&mut data, key);
        data.extend_from_slice(&4_u32.to_le_bytes());
        data.extend_from_slice(&value.to_le_bytes());
    }
    for &(name, shape, kind, offset) in tensors {
        string(&mut data, name);
        data.extend_from_slice(&(shape.len() as u32).to_le_bytes());
        for length in shape {
            data.extend_from_slice(&length.to_le_bytes());
        }
        data.extend_from_slice(&kind.to_le_bytes());
        data.extend_from_slice(&offset.to_le_bytes());
    }
    let alignment = alignment.filter(|&v| v != 0).unwrap_or(32) as usize;
    data.resize(data.len().div_ceil(alignment) * alignment + 162, 0);
    data
}

fn model(file_type: u32) -> Vec<u8> {
    fixture_gguf(
        "qwen3asr",
        file_type,
        1024,
        None,
        &[
            (MODEL_TENSORS[0], &[32], 8, 0),
            (MODEL_TENSORS[1], &[32], 8, 64),
            (MODEL_TENSORS[2], &[32], 8, 128),
        ],
    )
}

fn cpu_options() -> NativeQwenOptions {
    let mut options = NativeQwenOptions::new("模型.gguf", "native.dll");
    options.device = "cpu".into();
    options
}

fn engine_options(directory: &TestDir) -> NativeQwenOptions {
    let model_path = directory.path().join("测试模型.gguf");
    fs::write(&model_path, model(7)).unwrap();
    NativeQwenOptions::new(model_path, directory.path().join("crispasr.dll"))
}

fn engine(directory: &TestDir) -> NativeQwenEngine {
    let options = engine_options(directory);
    STATE.lock().vulkan_devices = &[DISCRETE];
    NativeQwenEngine::with_binding(options, binding()).unwrap()
}

fn count_calls(predicate: impl Fn(&Call) -> bool) -> usize {
    STATE
        .lock()
        .calls
        .iter()
        .filter(|call| predicate(call))
        .count()
}

#[test]
fn test_open_layout_and_failed_actual_device_check_release_owned_session() {
    let _fake = setup();
    STATE.lock().actual_device = Some(c"Vulkan0");
    let error = binding().open(&cpu_options()).err().unwrap();
    assert_eq!(error.code, "gpu_fallback_rejected");
    assert_eq!(error.message, "请求 CPU，运行库实际使用 Vulkan0。");
    assert_eq!(size_of::<OpenParams>(), 48);
    assert_eq!(std::mem::offset_of!(OpenParams, abi_version), 0);
    let state = STATE.lock();
    let [
        Call::Device(device),
        Call::Open {
            model,
            backend,
            params,
        },
        Call::Close(SESSION),
    ] = state.calls.as_slice()
    else {
        panic!("unexpected calls: {:?}", state.calls);
    };
    assert_eq!(device, "cpu");
    assert!(Path::new(model).is_absolute() && model.ends_with("模型.gguf"));
    assert_eq!(backend, "qwen3");
    assert_eq!(params.abi_version, 2);
    assert_eq!(params.verbosity, 0);
    assert_eq!(params.flash_attn, 1);
    assert_eq!(params.n_gpu_layers, -1);
    assert_eq!(params.reserved, [0; 6]);
}

#[test]
fn test_cpu_disables_gpu_and_preserves_threads_without_loading_vulkan() {
    let _fake = setup();
    // SAFETY: The test table follows the pinned ABI. No Vulkan registration is available.
    let binding = unsafe { NativeBinding::from_functions(FUNCTIONS, None) }.unwrap();
    let mut options = cpu_options();
    options.threads = 6;
    let session = binding.open(&options).unwrap();
    assert_eq!((session.device(), session.device_name()), ("CPU", "CPU"));
    let state = STATE.lock();
    assert_eq!(state.calls[0], Call::Device("cpu".into()));
    assert!(matches!(
        state.calls[1],
        Call::Open {
            params: OpenParams {
                use_gpu: 0,
                n_threads: 6,
                ..
            },
            ..
        }
    ));
    assert!(!state.calls.contains(&Call::Register));
}

#[test]
fn test_result_is_freed_on_success_and_invalid_utf8() {
    let _fake = setup();
    let mut session = binding().open(&cpu_options()).unwrap();
    let samples = vec![1.0; 16_000];
    {
        let mut state = STATE.lock();
        state.calls.clear();
        state.segments.push(c"\x1f");
        state.language = c"\x1c Japanese \x1f";
    }
    let result = session.recognize(&samples, None, "").unwrap();
    assert_eq!(result.text, "日本語");
    assert_eq!(result.language, "Japanese");
    assert_eq!(STATE.lock().calls.last(), Some(&Call::Free(RESULT)));

    {
        let mut state = STATE.lock();
        state.calls.clear();
        state.segments = vec![c"\xff"];
    }
    assert_eq!(
        session.recognize(&samples, None, "").unwrap_err().code,
        "inference_failed"
    );
    assert_eq!(STATE.lock().calls.last(), Some(&Call::Free(RESULT)));
    {
        let mut state = STATE.lock();
        state.calls.clear();
        state.segments = vec![c"text"];
        state.language = c"\xff";
    }
    assert_eq!(
        session.recognize(&samples, None, "").unwrap_err().code,
        "inference_failed"
    );
    assert_eq!(STATE.lock().calls.last(), Some(&Call::Free(RESULT)));
}

#[test]
fn test_null_result_reports_inference_error_without_freeing_null() {
    let _fake = setup();
    let mut session = binding().open(&cpu_options()).unwrap();
    {
        let mut state = STATE.lock();
        state.calls.clear();
        state.null_result = true;
    }
    assert_eq!(
        session
            .recognize(&[0.0; 16_000], Some("zh"), "")
            .unwrap_err()
            .code,
        "inference_failed"
    );
    assert_eq!(count_calls(|call| matches!(call, Call::Free(_))), 0);
}

#[test]
fn failed_parameter_restore_discards_the_session_once() {
    let _fake = setup();
    let dir = TestDir::new();
    for null_result in [false, true] {
        let engine = engine(&dir);
        engine.load().unwrap();
        {
            let mut state = STATE.lock();
            state.calls.clear();
            state.fail_tokens = Some(512);
            state.null_result = null_result;
        }
        assert_eq!(engine.warmup().unwrap_err().code, "native_parameter_failed");
        assert_eq!(engine.status().state, EngineState::Error);
        engine.close().unwrap();
        assert_eq!(
            STATE
                .lock()
                .calls
                .iter()
                .filter(|c| matches!(c, Call::Close(_)))
                .count(),
            1
        );
        STATE.lock().fail_tokens = None;
        STATE.lock().null_result = false;
        engine.load().unwrap();
        assert_eq!(engine.status().load_count, 2);
        engine.close().unwrap();
    }
}

#[test]
fn test_bounded_warmup_restores_generation_limit_even_after_failure() {
    let _fake = setup();
    let mut options = cpu_options();
    options.max_new_tokens = 83;
    let mut session = binding().open(&options).unwrap();
    {
        let mut state = STATE.lock();
        state.calls.clear();
        state.null_result = true;
    }
    assert_eq!(session.warmup(83).unwrap_err().code, "inference_failed");
    assert_eq!(
        STATE.lock().calls,
        [
            Call::Tokens(SESSION, 1),
            Call::Context(SESSION, String::new()),
            Call::Inference {
                session: SESSION,
                samples: vec![0.0; 16_000],
                language: Some("zh".into())
            },
            Call::Tokens(SESSION, 83),
        ]
    );
}

#[test]
fn test_missing_dll_is_an_actionable_api_error() {
    let path = TestDir::new();
    let error = NativeBinding::load(path.path().join("missing.dll"))
        .err()
        .unwrap();
    assert_eq!(error.code, "native_library_missing");
    assert_eq!(error.message, "找不到原生识别运行库。");
}

#[test]
fn test_abi_rejects_each_mismatch() {
    let _fake = setup();
    for (abi, size, version) in [(2, 48, c"0.8.45"), (1, 44, c"0.8.45"), (1, 48, c"0.8.44")] {
        {
            let mut state = STATE.lock();
            state.abi_version = abi;
            state.params_size = size;
            state.version = version;
        }
        // SAFETY: The table uses the pinned ABI and varies only the advertised values.
        let error = unsafe { NativeBinding::from_functions(FUNCTIONS, Some(vulkan_registry)) }
            .err()
            .unwrap();
        assert_eq!(error.code, "native_abi_mismatch");
        assert_eq!(error.message, "原生运行库版本或 ABI 不匹配。");
    }
}

#[test]
fn test_vulkan_prefers_discrete_then_string_order_and_honors_explicit_device() {
    let _fake = setup();
    STATE.lock().vulkan_devices = &[INTEGRATED, SECOND_DISCRETE, TENTH_DISCRETE];
    let binding = binding();
    let mut options = cpu_options();
    options.device = "vulkan".into();
    let session = binding.open(&options).unwrap();
    assert_eq!(session.device(), "Vulkan10");
    assert_eq!(session.device_name(), "Tenth discrete GPU");
    assert!(matches!(
        STATE.lock().calls[2],
        Call::Open {
            params: OpenParams { use_gpu: 1, .. },
            ..
        }
    ));
    drop(session);
    options.device = "Vulkan0".into();
    assert_eq!(binding.open(&options).unwrap().device(), "Vulkan0");
    assert_eq!(binding.devices().unwrap().len(), 4);
    options.device = "Vulkan1".into();
    let error = binding.open(&options).err().unwrap();
    assert_eq!(error.code, "vulkan_unavailable");
    assert_eq!(error.message, "没有可用的指定 Vulkan GPU。");
    assert_eq!(count_calls(|call| *call == Call::Register), 1);
}

#[test]
fn test_open_and_context_parameter_errors_preserve_session_ownership() {
    let _fake = setup();
    let binding = binding();
    let options = cpu_options();
    STATE.lock().fail_tokens = Some(options.max_new_tokens);
    let error = binding.open(&options).err().unwrap();
    assert_eq!(error.code, "native_parameter_failed");
    assert_eq!(error.message, "原生贪心解码设置失败。");
    assert_eq!(STATE.lock().calls.last(), Some(&Call::Close(SESSION)));
    STATE.lock().fail_tokens = None;
    let mut session = binding.open(&options).unwrap();
    STATE.lock().fail_context = true;
    let error = session.recognize(&[1.0], None, "").unwrap_err();
    assert_eq!(error.message, "上下文设置失败。");
    assert_eq!(
        count_calls(|call| matches!(call, Call::Inference { .. })),
        0
    );
    drop(session);
    assert_eq!(count_calls(|call| matches!(call, Call::Close(SESSION))), 2);
}

#[test]
fn test_loading_is_serialized_reused_and_explicitly_released() {
    let _fake = setup();
    let directory = TestDir::new();
    let engine = engine(&directory);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| engine.load().unwrap());
        }
    });
    assert_eq!(count_calls(|call| matches!(call, Call::Open { .. })), 1);
    let status = engine.status();
    assert_eq!(status.load_count, 1);
    assert_eq!(status.state, EngineState::Ready);
    assert_eq!(status.device.as_deref(), Some("Vulkan1"));
    assert_eq!(status.device_name.as_deref(), Some("Discrete GPU"));
    assert_eq!(status.runtime_version.as_deref(), Some(RUNTIME_VERSION));
    assert_eq!(status.dtype.as_deref(), Some("q8_0"));
    engine.close().unwrap();
    engine.close().unwrap();
    assert_eq!(count_calls(|call| *call == Call::Close(SESSION)), 1);
    engine.load().unwrap();
    assert_eq!(engine.status().load_count, 2);
    engine.close().unwrap();
    assert_eq!(count_calls(|call| *call == Call::Close(SESSION)), 2);
}

#[test]
fn test_pcm_context_and_language_are_forwarded_without_changes() {
    let _fake = setup();
    let directory = TestDir::new();
    let engine = engine(&directory);
    {
        let mut state = STATE.lock();
        state.segments = vec![c"\xe8\xaf\x86\xe5\x88\xab", c"\xe6\x96\x87\xe5\xad\x97"];
        state.language = c"Chinese";
    }
    engine.load().unwrap();
    let samples = vec![0.1; 16_000];
    let audio = AudioData::from_pcm16k(samples.clone(), None).unwrap();
    let result = engine
        .recognize(&audio, Some("Chinese"), "倭瓜；第 10 波")
        .unwrap();
    assert_eq!(result.text, "识别文字");
    assert_eq!(result.language, "Chinese");
    assert!(STATE.lock().calls.windows(2).any(|pair| pair
        == [
            Call::Context(SESSION, "倭瓜；第 10 波".into()),
            Call::Inference {
                session: SESSION,
                samples: samples.clone(),
                language: Some("zh".into())
            },
        ]));

    STATE.lock().language = c"ja";
    assert_eq!(
        engine.recognize(&audio, None, "").unwrap().language,
        "Japanese"
    );
    assert!(STATE.lock().calls.windows(2).any(|pair| pair
        == [
            Call::Context(SESSION, String::new()),
            Call::Inference {
                session: SESSION,
                samples: samples.clone(),
                language: None
            },
        ]));

    STATE.lock().language = c"  ";
    assert_eq!(
        engine
            .recognize(&audio, Some("English"), "")
            .unwrap()
            .language,
        "English"
    );
    assert_eq!(
        engine.recognize(&audio, None, "").unwrap().language,
        "unknown"
    );
    STATE.lock().language = c"Korean";
    assert_eq!(
        engine.recognize(&audio, None, "").unwrap().language,
        "Korean"
    );
    engine.close().unwrap();
}

#[test]
fn test_silence_does_not_hallucinate() {
    let _fake = setup();
    let directory = TestDir::new();
    let engine = engine(&directory);
    engine.load().unwrap();
    for amplitude in [0.0, 1e-7, -1e-7] {
        let result = engine
            .recognize(
                &AudioData::from_pcm16k(vec![amplitude; 16_000], None).unwrap(),
                None,
                "",
            )
            .unwrap();
        assert_eq!(result.text, "");
        assert_eq!(result.language, "unknown");
    }
    assert_eq!(
        count_calls(|call| matches!(call, Call::Context(..) | Call::Inference { .. })),
        0
    );
    engine.close().unwrap();
}

#[test]
fn test_failed_load_does_not_leave_a_ready_model() {
    let _fake = setup();
    let directory = TestDir::new();
    let engine = engine(&directory);
    STATE.lock().fail_open = true;
    let error = engine.load().unwrap_err();
    assert_eq!(error.code, "model_load_failed");
    assert_eq!(
        error.message,
        "原生模型加载失败，请检查模型完整性和可用显存。"
    );
    let status = engine.status();
    assert_eq!(status.state, EngineState::Error);
    assert_eq!(status.load_count, 0);
    assert_eq!(status.last_error.as_deref(), Some(error.message.as_str()));
    engine.close().unwrap();
    let audio = AudioData::from_pcm16k(vec![1.0; 16_000], None).unwrap();
    assert_eq!(
        engine.recognize(&audio, None, "").unwrap_err().message,
        "模型尚未加载。"
    );
    STATE.lock().fail_open = false;
    engine.load().unwrap();
    assert_eq!(engine.status().state, EngineState::Ready);
    assert_eq!(engine.status().last_error, None);
}

#[test]
fn test_status_does_not_wait_for_inference() {
    let _fake = setup();
    let directory = TestDir::new();
    let engine = engine(&directory);
    engine.load().unwrap();
    let (entered, wait_for_inference) = mpsc::channel();
    let (release_inference, release) = mpsc::channel();
    STATE.lock().inference_gate = Some((entered, Arc::new(Mutex::new(release))));
    thread::scope(|scope| {
        scope.spawn(|| {
            engine
                .recognize(&AudioData::from_pcm16k(vec![1.0], None).unwrap(), None, "")
                .unwrap();
        });
        wait_for_inference
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let (status, response) = mpsc::channel();
        let engine = &engine;
        scope.spawn(move || status.send(engine.status()).unwrap());
        let snapshot = response.recv_timeout(Duration::from_secs(5));
        release_inference.send(()).unwrap();
        assert_eq!(snapshot.unwrap().state, EngineState::Ready);
    });
}

#[test]
fn test_device_configuration_is_explicit() {
    let mut options = NativeQwenOptions::new("model", "library");
    assert_eq!(options.model_id, "Qwen/Qwen3-ASR-0.6B");
    assert_eq!(options.device, "vulkan");
    assert_eq!(options.precision, "q8_0");
    assert_eq!(options.threads, 4);
    assert_eq!(options.max_new_tokens, 512);
    for invalid in [
        "cuda",
        "cuda:0",
        "Vulkan-1",
        "",
        "auto",
        "Vulkan",
        "VulkanⅧ",
    ] {
        options.device = invalid.into();
        let error = options.validate().unwrap_err();
        assert_eq!(error.code, "invalid_options");
        assert_eq!(error.message, "原生设备须为 vulkan、VulkanN 或 cpu。");
    }
    for valid in ["cpu", "vulkan", "Vulkan01", "Vulkan²", "Vulkan１２"] {
        options.device = valid.into();
        options.validate().unwrap();
    }
    options.precision = "f32".into();
    assert_eq!(
        options.validate().unwrap_err().message,
        "不支持的模型精度。"
    );
    options.precision = "f16".into();
    for (threads, tokens) in [(0, 1), (1, 0), (1, 4097)] {
        options.threads = threads;
        options.max_new_tokens = tokens;
        assert_eq!(
            options.validate().unwrap_err().message,
            "线程数须为正整数，生成上限须为 1–4096。"
        );
    }
    for tokens in [1, 4096] {
        options.max_new_tokens = tokens;
        options.validate().unwrap();
    }
}

#[test]
fn test_bad_models_are_rejected_before_loading_native_code() {
    let directory = TestDir::new();
    let path = directory.path().join("bad.gguf");
    let mut invalid_counts = b"GGUF\x03\x00\x00\x00".to_vec();
    invalid_counts.extend_from_slice(&[0xff; 16]);
    for (payload, reason) in [
        (b"".as_slice(), "truncated metadata"),
        (b"GGUF", "truncated metadata"),
        (b"not a model", "requires GGUF v3"),
        (&invalid_counts, "invalid metadata count"),
    ] {
        fs::write(&path, payload).unwrap();
        let error = inspect_qwen_gguf(&path).unwrap_err();
        assert_eq!(error.code, "invalid_model");
        assert_eq!(
            error.message,
            format!("不兼容或不完整的 Qwen GGUF：{reason}")
        );
        let engine = NativeQwenEngine::new(NativeQwenOptions::new(
            &path,
            directory.path().join("missing.dll"),
        ))
        .unwrap();
        assert_eq!(engine.load().unwrap_err(), error);
    }
}

#[test]
fn test_gguf_checks_layout_precision_and_weight_extent() {
    let directory = TestDir::new();
    let path = directory.path().join("test.gguf");
    let data = model(7);
    fs::write(&path, &data).unwrap();
    let metadata = inspect_qwen_gguf(&path).unwrap();
    assert_eq!(metadata.architecture, "qwen3asr");
    assert_eq!(metadata.precision, "q8_0");
    assert_eq!(metadata.model_size, "0.6B");
    assert_eq!(metadata.tensors, 3);
    assert_eq!(metadata.bytes, data.len() as u64);
    fs::write(&path, &data[..data.len() - 1]).unwrap();
    assert!(
        inspect_qwen_gguf(&path)
            .unwrap_err()
            .message
            .ends_with("truncated weights")
    );

    let good: [(&str, &[u64], u32, u64); 3] = [
        (MODEL_TENSORS[0], &[1], 0, 0),
        (MODEL_TENSORS[1], &[1, 32], 1, 4),
        (MODEL_TENSORS[2], &[1, 1, 1, 32], 30, 68),
    ];
    fs::write(&path, fixture_gguf("qwen3asr", 1, 2048, Some(7), &good)).unwrap();
    let metadata = inspect_qwen_gguf(&path).unwrap();
    assert_eq!((metadata.precision, metadata.model_size), ("f16", "1.7B"));

    for (architecture, file_type, dimension, alignment, reason) in [
        ("qwen", 7, 1024, None, "requires CrispASR qwen3asr layout"),
        ("qwen3asr", 8, 1024, None, "requires F16 or Q8_0"),
        ("qwen3asr", 7, 512, None, "requires Qwen3-ASR 0.6B or 1.7B"),
        ("qwen3asr", 7, 1024, Some(0), "invalid alignment"),
        ("qwen3asr", 7, 1024, Some(4097), "invalid alignment"),
    ] {
        fs::write(
            &path,
            fixture_gguf(architecture, file_type, dimension, alignment, &good),
        )
        .unwrap();
        assert!(
            inspect_qwen_gguf(&path)
                .unwrap_err()
                .message
                .ends_with(reason)
        );
    }
    for (tensor, reason) in [
        ((MODEL_TENSORS[1], &[32][..], 8, 128), "invalid tensor"),
        ((MODEL_TENSORS[2], &[][..], 8, 128), "invalid tensor"),
        ((MODEL_TENSORS[2], &[0][..], 8, 128), "invalid shape"),
        ((MODEL_TENSORS[2], &[1 << 35][..], 8, 128), "invalid shape"),
        (
            (MODEL_TENSORS[2], &[31][..], 8, 128),
            "unsupported tensor type",
        ),
        (
            (MODEL_TENSORS[2], &[32][..], 9, 128),
            "unsupported tensor type",
        ),
        (
            (MODEL_TENSORS[2], &[32][..], 8, u64::MAX),
            "truncated weights",
        ),
        (("other", &[32][..], 8, 128), "missing required tensors"),
    ] {
        fs::write(
            &path,
            fixture_gguf("qwen3asr", 7, 1024, None, &[good[0], good[1], tensor]),
        )
        .unwrap();
        assert!(
            inspect_qwen_gguf(&path)
                .unwrap_err()
                .message
                .ends_with(reason)
        );
    }
}

#[test]
fn test_engine_checks_gguf_selection_and_reports_startup() {
    let directory = TestDir::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer = {
        let events = Arc::clone(&events);
        Arc::new(move |event| events.lock().push(event))
    };
    let mut options = engine_options(&directory);
    options.precision = "f16".into();
    let engine = NativeQwenEngine::with_progress(options.clone(), observer).unwrap();
    assert_eq!(engine.load().unwrap_err().message, "模型精度与配置不匹配。");
    assert_eq!(
        events
            .lock()
            .iter()
            .map(|event| (event.stage.as_str(), event.state))
            .collect::<Vec<_>>(),
        [
            ("native_model_validate", StartupState::Started),
            ("native_model_validate", StartupState::Failed)
        ]
    );
    options.precision = "q8_0".into();
    options.model_id = "Qwen/Qwen3-ASR-1.7B".into();
    let engine = NativeQwenEngine::new(options).unwrap();
    assert_eq!(
        engine.load().unwrap_err().message,
        "模型参数规模与选择的型号不匹配。"
    );
}

#[test]
fn test_recognizer_close_releases_engine_and_resets_warmup() {
    let _fake = setup();
    let directory = TestDir::new();
    let engine = engine(&directory);
    for load_count in 1..=2 {
        engine.load().unwrap();
        engine.warmup().unwrap();
        assert_eq!(engine.status().load_count, load_count);
        assert_eq!(
            count_calls(|call| *call == Call::Tokens(SESSION, 1)),
            load_count as usize
        );
        engine.close().unwrap();
        assert_eq!(engine.status().state, EngineState::Unloaded);
        assert_eq!(engine.warmup().unwrap_err().code, "model_not_ready");
        assert_eq!(
            count_calls(|call| *call == Call::Close(SESSION)),
            load_count as usize
        );
    }
}

fn write_times(path: &Path, times: FileTimes) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(times)
        .unwrap();
}

#[test]
fn test_gguf_cache_invalidates_metadata_and_identity_and_isolates_results() {
    let directory = TestDir::new();
    let path = directory.path().join("cached.gguf");
    let q8 = model(7);
    let f16 = model(1);
    assert_eq!(q8.len(), f16.len());
    fs::write(&path, &q8).unwrap();
    let mut first = inspect_qwen_gguf(&path).unwrap();
    first.precision = "caller mutation";
    assert_ne!(inspect_qwen_gguf(&path).unwrap(), first);
    let previous = fs::metadata(&path).unwrap();
    let modified = previous.modified().unwrap();

    fs::write(&path, &f16).unwrap();
    #[cfg(windows)]
    {
        write_times(&path, FileTimes::new().set_modified(modified));
        // This write preserves the full cache key on Windows.
        assert_eq!(inspect_qwen_gguf(&path).unwrap().precision, "q8_0");
    }
    let modified = modified + Duration::from_secs(1);
    write_times(&path, FileTimes::new().set_modified(modified));
    assert_eq!(inspect_qwen_gguf(&path).unwrap().precision, "f16");

    let mut longer = f16;
    longer.push(0);
    fs::write(&path, &longer).unwrap();
    write_times(&path, FileTimes::new().set_modified(modified));
    assert_eq!(inspect_qwen_gguf(&path).unwrap().bytes, longer.len() as u64);

    let old_file = File::open(&path).unwrap();
    let replacement = directory.path().join("replacement.gguf");
    let mut longer_q8 = q8;
    longer_q8.push(0);
    fs::write(&replacement, &longer_q8).unwrap();
    let times = FileTimes::new().set_modified(modified);
    #[cfg(windows)]
    let times = {
        use std::os::windows::fs::FileTimesExt;
        times.set_created(previous.created().unwrap())
    };
    write_times(&replacement, times);
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(inspect_qwen_gguf(&path).unwrap().precision, "q8_0");
    drop(old_file);

    let mut bad = longer_q8.clone();
    bad[0] = b'X';
    fs::write(&path, bad).unwrap();
    let modified = modified + Duration::from_secs(1);
    write_times(&path, FileTimes::new().set_modified(modified));
    for _ in 0..2 {
        let error = inspect_qwen_gguf(&path).unwrap_err();
        assert_eq!(error.code, "invalid_model");
        assert!(error.message.ends_with("requires GGUF v3"));
    }
    fs::write(&path, longer_q8).unwrap();
    write_times(&path, FileTimes::new().set_modified(modified));
    assert_eq!(inspect_qwen_gguf(&path).unwrap().precision, "q8_0");
    fs::remove_file(&path).unwrap();
    assert_eq!(inspect_qwen_gguf(&path).unwrap_err().code, "invalid_model");
}
