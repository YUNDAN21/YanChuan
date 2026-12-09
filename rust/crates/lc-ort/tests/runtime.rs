use std::path::PathBuf;

use lc_asr_core::AsrError;
use lc_ort::{CPU_PROVIDER, InferenceSession, cpu_session, initialize, suppress_error_dialogs};

#[test]
fn rejects_invalid_threads_before_accessing_model_or_runtime() {
    let error = cpu_session("missing-model.onnx", "onnxruntime.dll", 0)
        .err()
        .unwrap();
    assert_eq!(
        error,
        AsrError::new("invalid_options", "CPU 推理线程数必须是正整数。")
    );
}

#[test]
fn reports_missing_model_as_python_path_before_accessing_runtime() {
    let error = cpu_session(
        "./missing-model-directory/./absent.onnx",
        "onnxruntime.dll",
        1,
    )
    .err()
    .unwrap();
    let path = ["missing-model-directory", "absent.onnx"]
        .into_iter()
        .collect::<PathBuf>();
    assert_eq!(
        error,
        AsrError::new(
            "endpoint_model_missing",
            format!("检测模型不存在：{}", path.display())
        )
    );
}

#[test]
fn rejects_a_dll_name_without_an_absolute_path() {
    assert_eq!(
        initialize("onnxruntime.dll").unwrap_err(),
        AsrError::new("invalid_options", "ONNX Runtime DLL 必须使用完整路径。")
    );
}

#[test]
#[ignore = "requires LC_REAL_MODELS=1, LC_ORT_DLL and LC_MODELS"]
fn initializes_runtime_once_and_checks_real_model_input_names() {
    suppress_error_dialogs();
    assert_eq!(std::env::var("LC_REAL_MODELS").as_deref(), Ok("1"));
    let dll = PathBuf::from(std::env::var_os("LC_ORT_DLL").expect("set LC_ORT_DLL"));
    let models = PathBuf::from(std::env::var_os("LC_MODELS").expect("set LC_MODELS"));
    let alternate_dll = dll.with_file_name("b1-different-onnxruntime.dll");
    assert_eq!(
        initialize(&alternate_dll).unwrap_err(),
        AsrError::new("dependency_missing", "请安装 livecaptions-asr[endpoint]。")
    );
    initialize(&dll).unwrap();
    initialize(dll.canonicalize().unwrap()).unwrap();
    let error = initialize(&alternate_dll).unwrap_err();
    assert_eq!(error.code, "invalid_options");
    assert!(error.message.contains("已从"));
    assert!(error.message.contains("b1-different-onnxruntime.dll"));

    for (model, inputs) in [
        ("silero_vad.onnx", &["input", "state", "sr"][..]),
        ("smart-turn-v3.2-cpu.onnx", &["input_features"][..]),
    ] {
        let session = cpu_session(models.join("endpoint").join(model), &dll, 4).unwrap();
        assert_eq!(session.providers(), &[CPU_PROVIDER]);
        assert!(session.has_inputs(inputs));
        assert!(session.has_inputs(&inputs[..1]));
        assert!(!session.has_inputs(&["unexpected_input"]));
    }
}
