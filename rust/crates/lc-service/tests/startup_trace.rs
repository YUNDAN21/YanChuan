mod support;

use std::cell::RefCell;
use std::fs;
use std::sync::Arc;

use lc_asr_core::{StartupEvent, StartupState};
use lc_service::events::{EventObserver, publish_locked};
use lc_service::startup_trace::{StartupTrace, progress_payload, rotate_log};
use parking_lot::Mutex;
use serde_json::{Value, json};
use support::Scratch;

fn stage(stage: &str, state: StartupState, seconds: f64) -> StartupEvent {
    StartupEvent {
        stage: stage.into(),
        state,
        seconds,
    }
}

#[test]
fn test_oversized_log_keeps_one_older_generation() {
    let scratch = Scratch::new();
    let path = scratch.path().join("startup.jsonl");
    let rotated = scratch.path().join("startup.jsonl.1");
    rotate_log(&path, 10);
    fs::write(&path, "x".repeat(11)).unwrap();
    rotate_log(&path, 10);
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(&rotated).unwrap(), "x".repeat(11));
    fs::write(&path, "y".repeat(5)).unwrap();
    rotate_log(&path, 10);
    assert_eq!(fs::read_to_string(&path).unwrap(), "y".repeat(5));
    fs::write(&path, "z".repeat(20)).unwrap();
    rotate_log(&path, 10);
    assert_eq!(fs::read_to_string(&rotated).unwrap(), "z".repeat(20));
}

#[test]
fn test_trace_appends_attempts_and_finishes_at_recording_once() {
    let scratch = Scratch::new();
    let path = scratch.path().join("desktop").join("startup.jsonl");
    let events = Mutex::new(Vec::new());
    let states = RefCell::new(Vec::new());
    let trace = StartupTrace::new(&path, |event| events.lock().push(event));
    trace.emit(stage("weights_load", StartupState::Started, 0.0));
    trace.emit(stage("weights_load", StartupState::Completed, 1.25));
    trace.state_handler(|state| states.borrow_mut().push(state.to_owned()))("recording");
    trace.emit(stage("qwen_model", StartupState::Reused, 0.0));
    trace.finish(StartupState::Failed);
    trace.finish(StartupState::Cancelled);
    let other = StartupTrace::new(&path, |event| events.lock().push(event));
    other.finish(StartupState::Cancelled);

    let text = fs::read_to_string(&path).unwrap();
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0]["attempt"], trace.id());
    assert_eq!(rows[5]["attempt"], other.id());
    assert_ne!(trace.id(), other.id());
    assert_eq!(*states.borrow(), ["recording"]);
    let event_states: Vec<_> = events
        .lock()
        .iter()
        .filter(|event| event.stage == "startup_total")
        .map(|event| event.state)
        .collect();
    assert_eq!(
        event_states,
        [
            StartupState::Started,
            StartupState::Completed,
            StartupState::Started,
            StartupState::Cancelled
        ]
    );
    for record in rows {
        let keys: Vec<_> = record
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "attempt",
                "timestamp",
                "elapsed_seconds",
                "stage",
                "state",
                "seconds"
            ]
        );
        assert!(record["timestamp"].as_str().unwrap().ends_with("+00:00"));
        assert!(record["elapsed_seconds"].as_f64().unwrap() >= 0.0);
    }
    assert!(text.lines().next().unwrap().ends_with("\"seconds\": 0.0}"));
    assert_eq!(text.contains("\r\n"), cfg!(windows));
}

#[test]
fn test_startup_trace_storage_failure_still_reports_progress() {
    const PROBE: &str = "LC_SERVICE_TEST_STARTUP_LOG_FAILURE";
    if std::env::var_os(PROBE).is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "test_startup_trace_storage_failure_still_reports_progress",
                "--nocapture",
            ])
            .env(PROBE, "1");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            child.creation_flags(CREATE_NO_WINDOW);
        }
        let output = child.output().unwrap();
        assert!(output.status.success(), "startup trace probe failed");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().filter(|line| {
            line.contains(" ERROR livecaptions_service.startup_trace: Cannot write startup timing log")
        }).count(), 2);
        return;
    }
    let scratch = Scratch::new();
    let events = Mutex::new(Vec::new());
    let trace = StartupTrace::new(scratch.path(), |event| events.lock().push(event));
    trace.finish(StartupState::Completed);
    let events = events.lock();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].stage, "startup_total");
    assert_eq!(events[1].state, StartupState::Completed);
}

#[test]
fn finish_does_not_wait_for_an_observer_holding_an_external_lock() {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    let scratch = Scratch::new();
    let path = scratch.path().join("startup.jsonl");
    let events = Mutex::new(Vec::new());
    let external = Mutex::new(());
    let (entered, in_observer) = mpsc::channel();
    let trace = StartupTrace::new(&path, |event| {
        if event.stage == "engine_load" {
            entered.send(()).unwrap();
            let _external = external.lock();
        }
        events.lock().push(event);
    });
    thread::scope(|scope| {
        let held = external.lock();
        scope.spawn(|| trace.emit(stage("engine_load", StartupState::Completed, 0.5)));
        in_observer.recv_timeout(Duration::from_secs(1)).unwrap();
        let (done, finished) = mpsc::channel();
        let trace = &trace;
        scope.spawn(move || {
            trace.finish(StartupState::Completed);
            done.send(()).unwrap();
        });
        let finished_before_unlock = finished.recv_timeout(Duration::from_secs(1)).is_ok();
        drop(held);
        assert!(finished_before_unlock);
    });
    trace.emit(stage("late", StartupState::Completed, 1.0));
    let events = events.lock();
    assert_eq!(
        events
            .iter()
            .map(|event| event.stage.as_str())
            .collect::<Vec<_>>(),
        ["startup_total", "engine_load", "startup_total"]
    );
    let log = fs::read_to_string(path).unwrap();
    assert_eq!(
        log.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["stage"].clone())
            .collect::<Vec<_>>(),
        ["startup_total", "engine_load", "startup_total"].map(Value::from),
    );
}

#[test]
fn startup_progress_only_projects_finite_float_seconds() {
    assert_eq!(
        progress_payload(&stage("runtime_setup", StartupState::Started, 0.0)).unwrap(),
        json!({"stage":"runtime_setup","state":"started","seconds":0.0})
    );
    assert!(
        progress_payload(&stage(
            "runtime_setup",
            StartupState::Started,
            f64::INFINITY
        ))
        .is_err()
    );
}

#[test]
fn event_publication_uses_snapshot_sequence_and_survives_observer_panic() {
    let (send, receive) = crossbeam_channel::unbounded();
    let observer: Arc<EventObserver> = Arc::new(move |event| {
        send.send(event).unwrap();
    });
    let mut sequence = 0;
    let panics = |_| panic!("fixture observer panic");
    publish_locked(None, &mut sequence, None, "state", json!({}));
    publish_locked(Some(&panics), &mut sequence, None, "progress", Value::Null);
    publish_locked(
        Some(observer.as_ref()),
        &mut sequence,
        Some("s"),
        "finished",
        Value::Null,
    );
    let event = receive.try_recv().unwrap();
    assert_eq!(sequence, 3);
    assert_eq!(event.sequence, sequence);
    assert_eq!(event.session_id.as_deref(), Some("s"));
    assert_eq!(event.name, "finished");
    assert!(event.payload.is_null());
}

#[test]
fn test_runner_reports_device_start_after_warmup_and_before_recording() {
    use lc_asr_core::{AudioData, EngineStatus, Recognition, RecognitionEngine, Result};
    use lc_asr_pipeline::{Recognizer, RecognizerOptions};
    use lc_asr_segment::EnergySegmenter;
    use lc_capture::{
        Capture, CaptureState, CaptureStatus, SessionCallbacks, SessionRunner, StopSignal,
    };

    struct Engine(Arc<Mutex<Vec<&'static str>>>);

    impl RecognitionEngine for Engine {
        fn status(&self) -> EngineStatus {
            EngineStatus::new("fixture")
        }

        fn load(&self) -> Result<()> {
            self.0.lock().push("load");
            Ok(())
        }

        fn recognize(&self, _: &AudioData, _: Option<&str>, _: &str) -> Result<Recognition> {
            self.0.lock().push("warmup");
            Ok(Recognition {
                text: String::new(),
                language: "unknown".into(),
            })
        }
    }

    struct CaptureFixture(Arc<Mutex<Vec<&'static str>>>);

    impl Capture for CaptureFixture {
        fn start(&self) -> Result<()> {
            self.0.lock().push("device");
            Ok(())
        }

        fn stop(&self) -> Result<()> {
            Ok(())
        }

        fn heartbeat(&self) {}

        fn status(&self) -> CaptureStatus {
            CaptureStatus::new(CaptureState::Stopped, 0.1)
        }

        fn window(&self, _: f64, _: f64) -> Result<AudioData> {
            AudioData::from_pcm16k(vec![0.0; 1600], None)
        }
    }

    let scratch = Scratch::new();
    let stages = Mutex::new(Vec::new());
    let order = Arc::new(Mutex::new(Vec::new()));
    let audio_order = Arc::clone(&order);
    let trace = StartupTrace::new(scratch.path().join("startup.jsonl"), |event| {
        if event.state == StartupState::Completed {
            stages.lock().push(event.stage);
        }
    });
    let recognizer = Recognizer::new(
        Arc::new(Engine(Arc::clone(&order))),
        None,
        RecognizerOptions::default(),
    )
    .unwrap();
    let runner = SessionRunner::new(
        Arc::new(recognizer),
        || Ok(Box::new(EnergySegmenter::default())),
        move || Ok(Arc::new(CaptureFixture(Arc::clone(&audio_order)))),
    );
    let state = trace.state_handler(|value| {
        if value == "recording" {
            order.lock().push("recording");
        }
    });
    let mut on_state = |value: lc_capture::SessionState| state(value.as_str());
    let progress = |event| trace.emit(event);
    let mut ignore_events = |_| {};
    let mut callbacks = SessionCallbacks::new(&mut ignore_events, &mut on_state);
    callbacks.on_progress = Some(&progress);
    runner
        .run(
            "auto",
            &StopSignal::default(),
            &StopSignal::default(),
            callbacks,
        )
        .unwrap();

    assert_eq!(*order.lock(), ["load", "warmup", "device", "recording"]);
    assert!(stages.lock().ends_with(&[
        "stream_setup".into(),
        "audio_start".into(),
        "startup_total".into()
    ]));
}
