mod e1_support;
mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::thread;
use std::time::Duration;

use crossbeam_channel::bounded;
use e1_support::*;
use lc_service::{ConfigureModels, ServiceFacade};
use support::Scratch;

fn finished(service: &lc_service::DesktopService, mode: &str, cancel: bool) {
    service.start(request(mode)).unwrap();
    recording(service);
    end(service, cancel);
}

#[test]
fn test_idle_deadline_after_end_and_error() {
    for (mode, fail, cancel) in [
        ("meeting", false, false),
        ("captions", true, false),
        ("captions", false, true),
    ] {
        let root = Scratch::new();
        let runtime = Arc::new(FakeRuntime::default());
        if fail {
            *runtime.failure.lock() = Some(lc_asr_core::AsrError::new(
                "capture_failed",
                "fixture failure",
            ));
        }
        let (gate, close) = Gate::setup();
        *runtime.close_gate.lock() = Some(gate);
        let (service, _) = with_options(
            options(root.path()),
            runtime.clone(),
            Arc::new(NoHttp),
            None,
            Duration::from_millis(20),
        );
        finished(&service, mode, cancel);
        close.entered();
        assert_eq!(runtime.closes.load(SeqCst), 0);
        assert_eq!(
            service.snapshot().unwrap().state,
            if fail { "error" } else { "ended" }
        );
        close.release();
        until(|| runtime.closes.load(SeqCst) == 1);
        service.close().unwrap();
        assert_eq!(runtime.closes.load(SeqCst), 1);
    }
}

#[test]
fn test_start_cancels_even_an_expired_timer_waiting_for_control() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let hook = Arc::new(FakeSummary::default());
    let timeout = Duration::from_millis(200);
    let (service, _) = with_options(
        options(root.path()),
        runtime.clone(),
        Arc::new(NoHttp),
        Some(hook.clone()),
        timeout,
    );
    finished(&service, "captions", false);
    let (gate, retire) = Gate::setup();
    *hook.retire_gate.lock() = Some(gate);
    let start = thread::spawn({
        let service = service.clone();
        move || service.start(request("captions")).unwrap()
    });
    retire.entered();
    thread::sleep(timeout + Duration::from_millis(30));
    assert_eq!(runtime.closes.load(SeqCst), 0);
    retire.release();
    start.join().unwrap();
    recording(&service);
    assert_eq!(runtime.closes.load(SeqCst), 0);
    assert_eq!(runtime.loads.load(SeqCst), 1);
    end(&service, false);
    until(|| runtime.closes.load(SeqCst) == 1);
}

fn cpu_model(model: &str) -> ConfigureModels {
    ConfigureModels {
        selected_model: model.into(),
        source: "huggingface".into(),
        directory: None,
        model_file: None,
        device: Some("cpu".into()),
    }
}

#[test]
fn test_unload_serializes_start_exit_and_model_switch() {
    for action in ["start", "exit", "switch"] {
        let root = Scratch::new();
        let runtime = Arc::new(FakeRuntime::default());
        let (gate, close) = Gate::setup();
        *runtime.close_gate.lock() = Some(gate);
        let (service, _) = with_options(
            options(root.path()),
            runtime.clone(),
            Arc::new(NoHttp),
            None,
            Duration::from_millis(25),
        );
        finished(&service, "captions", false);
        close.entered();
        let (done_tx, done_rx) = bounded(1);
        let thread = thread::spawn({
            let service = service.clone();
            move || {
                match action {
                    "start" => {
                        service.start(request("captions")).unwrap();
                    }
                    "exit" => service.close().unwrap(),
                    _ => {
                        service.configure_models(cpu_model("qwen-0.6b")).unwrap();
                    }
                }
                done_tx.send(()).unwrap();
            }
        });
        assert!(done_rx.recv_timeout(Duration::from_millis(30)).is_err());
        assert_eq!(service.snapshot().unwrap().state, "ended");
        close.release();
        done_rx.recv_timeout(LIMIT).unwrap();
        thread.join().unwrap();
        assert_eq!(runtime.closes.load(SeqCst), 1);
        service.close().unwrap();
    }
}

#[test]
fn test_switch_then_idle_unloads_new_model_and_keeps_device() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, _) = with_options(
        options(root.path()),
        runtime.clone(),
        Arc::new(NoHttp),
        None,
        Duration::from_millis(70),
    );
    finished(&service, "captions", false);
    assert_eq!(
        service
            .configure_models(cpu_model("qwen-1.7b"))
            .unwrap()
            .settings
            .device,
        "cpu"
    );
    assert_eq!(runtime.closes.load(SeqCst), 1);
    finished(&service, "captions", false);
    // Re-saving the effective model preserves the active deadline.
    service.configure_models(cpu_model("qwen-1.7b")).unwrap();
    until(|| runtime.closes.load(SeqCst) == 2);
    assert_eq!(runtime.loads.load(SeqCst), 2);
    assert_eq!(service.model_inventory().unwrap().settings.device, "cpu");
}

#[test]
fn test_file_task_arms_idle_unload_without_opening_capture() {
    for fail in [false, true] {
        let root = Scratch::new();
        let runtime = Arc::new(FakeRuntime::default());
        if fail {
            *runtime.failure.lock() = Some(lc_asr_core::AsrError::new(
                "inference_failed",
                "fixture file failure",
            ));
        }
        let (service, _) = with_options(
            options(root.path()),
            runtime.clone(),
            Arc::new(NoHttp),
            None,
            Duration::from_millis(30),
        );
        service
            .configure_recording_retention("all", 10, None)
            .unwrap();
        service.start(file_request(root.path())).unwrap();
        assert!(service.wait(LIMIT));
        until(|| runtime.closes.load(SeqCst) == 1);
        let snapshot = service.snapshot().unwrap();
        assert_eq!(snapshot.state, if fail { "error" } else { "ended" });
        assert!(snapshot.meeting.unwrap().recording_path.is_none());
        assert_eq!(runtime.captures.load(SeqCst), 0);
    }
}
