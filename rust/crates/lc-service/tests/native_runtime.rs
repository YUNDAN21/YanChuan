mod e1_support;
mod support;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use e1_support::*;
use lc_service::endpoint_assets::EndpointValidator;
use lc_service::runtime::DesktopRuntime;
use lc_service::{ConfigureModels, DesktopService, ModelSettings, ServiceFacade};
use support::Scratch;

#[test]
fn test_idle_service_does_not_load_models_but_initializes_numpy_on_main_thread() {
    let root = Scratch::new();
    let mut args = options(root.path());
    args.native_library = Some(root.path().join("nonexistent-native.dll"));
    let service = DesktopService::new(args, None).unwrap();
    assert_eq!(service.snapshot().unwrap().state, "idle");
    assert_eq!(service.snapshot().unwrap().sequence, 0);
    assert_eq!(service.snapshot().unwrap().audio_source.source, "both");
    assert!(
        service
            .model_inventory()
            .unwrap()
            .assets
            .iter()
            .all(|asset| !asset.ready)
    );
    service.close().unwrap();
}

#[test]
fn test_runtime_switch_releases_models_and_missing_assets_are_actionable() {
    let root = Scratch::new();
    let fake_library = root.path().join("selected-native.dll");
    fs::write(&fake_library, b"fixture; never loaded").unwrap();
    let validator = Arc::new(EndpointValidator::new(root.path().join("missing-ort.dll")));
    let runtime = DesktopRuntime::new(
        root.path().into(),
        Some(fake_library.clone()),
        validator,
        ModelSettings::default(),
        None,
    )
    .unwrap();
    assert_eq!(runtime.library_path(), fake_library);
    let (desktop, events) = with_options(
        options(root.path()),
        Arc::new(FakeRuntime::default()),
        Arc::new(NoHttp),
        None,
        LIMIT,
    );
    desktop.close().unwrap();
    assert!(events.is_empty());

    let (send, events) = crossbeam_channel::unbounded();
    let observer = Arc::new(move |event| {
        let _ = send.send(event);
    });
    let mut args = options(root.path());
    args.native_library = Some(fake_library);
    let service = DesktopService::new(args, Some(observer)).unwrap();
    service.configure_schedule(5, false).unwrap();
    service.start(file_request(root.path())).unwrap();
    assert!(service.wait(LIMIT));
    assert_eq!(service.snapshot().unwrap().state, "error");
    assert_eq!(
        after_join(&events, "error")[0].payload,
        "识别模型尚未下载，请在“模型管理”中下载或选择兼容 GGUF；旧 safetensors 缓存继续保留"
    );
}

#[test]
fn test_native_runtime_releases_models_on_switch_and_service_shutdown() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, _) = service(root.path(), runtime.clone());
    service.start(request("captions")).unwrap();
    recording(&service);
    end(&service, false);
    let request = ConfigureModels {
        selected_model: "qwen-1.7b".into(),
        source: "huggingface".into(),
        directory: None,
        model_file: None,
        device: Some("cpu".into()),
    };
    service.configure_models(request).unwrap();
    assert_eq!(runtime.closes.load(SeqCst), 1);
    service.start(e1_support::request("captions")).unwrap();
    recording(&service);
    service.close().unwrap();
    service.close().unwrap();
    assert_eq!(runtime.closes.load(SeqCst), 2);
}

#[test]
fn open_meeting_distinguishes_missing_directory_from_outside_root() {
    let root = Scratch::new();
    let service = DesktopService::new(options(root.path()), None).unwrap();
    let missing = root.path().join("data").join("meetings").join("missing");
    assert_eq!(
        service.open_meeting(&missing).unwrap_err().message,
        "会议记录不存在"
    );
    assert_eq!(
        service
            .open_meeting(&root.path().join("outside"))
            .unwrap_err()
            .message,
        "会议记录不在当前项目的记录目录中"
    );
}
