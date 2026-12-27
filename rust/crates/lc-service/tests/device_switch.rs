mod e1_support;
mod support;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use e1_support::*;
use lc_service::{ConfigureModels, ModelSettings, ServiceFacade};
use support::Scratch;

pub fn model(device: Option<&str>) -> ConfigureModels {
    ConfigureModels {
        selected_model: "qwen-0.6b".into(),
        source: "huggingface".into(),
        directory: None,
        model_file: None,
        device: device.map(str::to_owned),
    }
}

#[test]
fn test_legacy_default_saved_device_and_cli_override() {
    let root = Scratch::new();
    let path = root.path().join("data/model-settings.json");
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"selected_model":"qwen-0.6b","source":"huggingface","directory":null,"model_file":null}"#).unwrap();
    assert_eq!(ModelSettings::load(&path).unwrap().device, "vulkan");
    let (desktop, _) = service(root.path(), Arc::default());
    desktop.configure_models(model(Some("cpu"))).unwrap();
    desktop.close().unwrap();
    let saved = fs::read(&path).unwrap();
    let mut overridden = options(root.path());
    overridden.device = Some("Vulkan2".into());
    let (desktop, events) = with_options(overridden, Arc::default(), Arc::new(NoHttp), None, LIMIT);
    assert_eq!(
        desktop.model_inventory().unwrap().settings.device,
        "Vulkan2"
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
    desktop.configure_models(model(None)).unwrap();
    assert_eq!(ModelSettings::load(&path).unwrap().device, "Vulkan2");
    assert_eq!(
        after_join(&events, "models.configured")[0].payload["device"],
        "Vulkan2"
    );
}

#[test]
fn test_runtime_switch_releases_once_and_passes_device_to_engine() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, _) = service(root.path(), runtime.clone());
    service.start(request("captions")).unwrap();
    recording(&service);
    end(&service, false);
    service.configure_models(model(Some("cpu"))).unwrap();
    service.configure_models(model(Some("cpu"))).unwrap();
    assert_eq!(runtime.closes.load(SeqCst), 1);
    assert_eq!(runtime.configured.lock().as_ref().unwrap().device, "cpu");
    service.start(request("captions")).unwrap();
    recording(&service);
    service.close().unwrap();
    assert_eq!(runtime.closes.load(SeqCst), 2);
}

#[test]
fn test_service_switch_persistence_reject_active_and_failed_save() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, events) = service(root.path(), runtime.clone());
    let path = root.path().join("data/model-settings.json");
    service.configure_models(model(Some("cpu"))).unwrap();
    let before = fs::read(&path).unwrap();
    service.start(request("captions")).unwrap();
    recording(&service);
    assert_eq!(
        service
            .configure_models(model(Some("Vulkan0")))
            .unwrap_err()
            .message,
        "请先停止转写，再切换模型、推理设备或目录"
    );
    end(&service, false);
    // Temporary files are now unique to each save. Force the write to fail
    // at the shared settings lock without changing the saved configuration.
    let lock = path.with_extension("lc-settings.lock");
    fs::rename(&lock, root.path().join("previous-lock")).unwrap();
    fs::create_dir(&lock).unwrap();
    assert!(service.configure_models(model(Some("Vulkan0"))).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(runtime.configured.lock().as_ref().unwrap().device, "cpu");
    assert_eq!(runtime.closes.load(SeqCst), 0);
    assert_eq!(after_join(&events, "models.configured").len(), 1);
}

#[test]
fn test_service_configuration_api_and_active_guard() {
    let root = Scratch::new();
    let (service, _) = service(root.path(), Arc::default());
    assert_eq!(
        service.model_inventory().unwrap().runtime,
        "crispasr-0.8.45-lc1"
    );
    assert!(
        service
            .model_inventory()
            .unwrap()
            .assets
            .iter()
            .all(|asset| !asset.ready)
    );
    service.start(request("captions")).unwrap();
    recording(&service);
    assert!(service.configure_models(model(Some("cpu"))).is_err());
    service.close().unwrap();
    assert_eq!(
        service
            .configure_models(model(Some("cpu")))
            .unwrap_err()
            .message,
        "应用正在退出"
    );
}
