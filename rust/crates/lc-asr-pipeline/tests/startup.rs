mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use common::{Engine, recognizer};
use lc_asr_core::{
    AsrError, AudioData, EngineStatus, LiveRecognizer, Recognition, RecognitionEngine, Result,
    StartupEvent, StartupState, StartupTimer,
};
use lc_asr_pipeline::{Recognizer, RecognizerOptions};
use lc_pycompat::round_ndigits;

#[test]
fn test_phase_reports_failure_and_preserves_the_exception() {
    let events = Mutex::new(Vec::<StartupEvent>::new());
    let observer = |event| events.lock().unwrap().push(event);
    let failure = AsrError::new("model_failed", "model failed");
    let before = Instant::now();
    let result: Result<()> =
        StartupTimer::new(Some(&observer)).phase("load", || Err(failure.clone()));
    assert_eq!(result.unwrap_err(), failure);
    let events = events.into_inner().unwrap();
    assert_eq!(
        events[0],
        StartupEvent {
            stage: "load".into(),
            state: StartupState::Started,
            seconds: 0.0
        }
    );
    assert_eq!(events[1].stage, "load");
    assert_eq!(events[1].state, StartupState::Failed);
    assert_eq!(events.len(), 2);
    assert!((0.0..=round_ndigits(before.elapsed().as_secs_f64(), 4)).contains(&events[1].seconds));
}

#[test]
fn test_observer_failure_does_not_interrupt_loading() {
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    api.prepare(Some(&|_| panic!("display unavailable")))
        .unwrap();
    assert_eq!(engine.status().load_count, 1);
    assert_eq!(engine.calls.lock().unwrap().len(), 1);
}

#[test]
fn test_prepare_reports_warmup_reuse_and_failure_recovery() {
    let engine = Arc::new(Engine {
        model_failure: Some(1),
        ..Engine::default()
    });
    let api = recognizer(engine.clone());
    let api: &dyn LiveRecognizer = &api;
    let events = Mutex::new(Vec::<StartupEvent>::new());
    let observer = |event| events.lock().unwrap().push(event);
    assert_eq!(
        api.prepare(Some(&observer)).unwrap_err().message,
        "model failed"
    );
    api.prepare(Some(&observer)).unwrap();
    api.prepare(Some(&observer)).unwrap();
    assert_eq!(engine.calls.lock().unwrap().len(), 2);
    let events = events.into_inner().unwrap();
    let terminal = events
        .iter()
        .filter(|event| event.state != StartupState::Started)
        .map(|event| (event.stage.as_str(), event.state))
        .collect::<Vec<_>>();
    use StartupState::{Completed, Failed, Reused};
    assert_eq!(
        terminal,
        [
            ("recognizer_queue", Completed),
            ("engine_load", Completed),
            ("warmup", Failed),
            ("recognizer_prepare", Failed),
            ("recognizer_queue", Completed),
            ("engine_load", Completed),
            ("warmup", Completed),
            ("recognizer_prepare", Completed),
            ("recognizer_queue", Completed),
            ("engine_load", Completed),
            ("warmup", Reused),
            ("recognizer_prepare", Completed),
        ]
    );
}

#[test]
fn close_resets_dedicated_warmup() {
    #[derive(Default)]
    struct Dedicated {
        engine: Engine,
        warmups: AtomicUsize,
        closes: AtomicUsize,
    }
    impl RecognitionEngine for Dedicated {
        fn status(&self) -> EngineStatus {
            self.engine.status()
        }
        fn load(&self) -> Result<()> {
            self.engine.load()
        }
        fn recognize(&self, _: &AudioData, _: Option<&str>, _: &str) -> Result<Recognition> {
            panic!("dedicated warmup was bypassed");
        }
        fn warmup(&self) -> Result<()> {
            self.warmups.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn close(&self) -> Result<()> {
            self.closes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
    let engine = Arc::new(Dedicated::default());
    let api = Recognizer::new(engine.clone(), None, RecognizerOptions::default()).unwrap();
    api.prepare(None).unwrap();
    api.prepare(None).unwrap();
    assert_eq!(engine.warmups.load(Ordering::Relaxed), 1);
    api.close().unwrap();
    api.prepare(None).unwrap();
    assert_eq!(engine.warmups.load(Ordering::Relaxed), 2);
    assert_eq!(engine.closes.load(Ordering::Relaxed), 1);
}
