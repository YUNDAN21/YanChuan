use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use lc_service::translation::{CaptionTranslation, CaptionTranslationState, TranslatorFactory};
use lc_service::{CaptionEntry, CaptionSettings, MeetingSettings};
use lc_translation::{TranslationResult, TranslationWorkerOptions, Translator};

struct Echo;
impl Translator for Echo {
    fn translate(&self, text: &str, _: &str, target: &str) -> Result<String, String> {
        Ok(format!("{target}:{text}"))
    }
}

fn factory() -> Arc<TranslatorFactory> {
    Arc::new(|_| Ok(Arc::new(Echo)))
}

fn caption(key: &str, text: &str, pending: bool) -> CaptionEntry {
    CaptionEntry {
        key: key.into(),
        text: text.into(),
        start_seconds: 2.0,
        pending,
    }
}

fn worker() -> (CaptionTranslation, mpsc::Receiver<TranslationResult>) {
    worker_with_options(TranslationWorkerOptions {
        debounce: Duration::ZERO,
        ..Default::default()
    })
}

fn worker_with_options(
    options: TranslationWorkerOptions,
) -> (CaptionTranslation, mpsc::Receiver<TranslationResult>) {
    let (tx, rx) = mpsc::channel();
    (
        CaptionTranslation::with_options(
            Arc::new(move |r| {
                let _ = tx.send(r);
            }),
            options,
        ),
        rx,
    )
}

fn sync(
    state: &mut CaptionTranslationState,
    worker: &CaptionTranslation,
    config: &CaptionSettings,
    factory: &TranslatorFactory,
) -> bool {
    state
        .sync(worker, config, &MeetingSettings::default(), factory)
        .unwrap()
}

fn submit(worker: &CaptionTranslation, units: Vec<lc_translation::TranslationUnit>) {
    for unit in units {
        worker.submit(unit);
    }
}

fn receive(
    state: &mut CaptionTranslationState,
    worker: &CaptionTranslation,
    rx: &mpsc::Receiver<TranslationResult>,
) -> TranslationResult {
    let result = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    state.apply_result(worker, result, str::to_owned).unwrap()
}

#[test]
fn test_service_translation_pairing_settings_and_original_preservation() {
    let (worker, rx) = worker();
    let mut state = CaptionTranslationState::default();
    let factory = factory();
    let mut config = CaptionSettings {
        target_language: "ja".into(),
        ..Default::default()
    };
    assert_eq!(worker.generation(), None);
    assert_eq!(worker.configure(None, "zh").unwrap(), None);
    assert!(sync(&mut state, &worker, &config, &*factory));
    assert_eq!(worker.generation(), Some(0));
    assert!(!sync(&mut state, &worker, &config, &*factory));
    state.begin(&worker, "auto", "ja").unwrap();
    state.observe_language("Chinese");
    state.observe_language("unknown");
    state.observe_language("auto");
    let original = caption("c1", "今天开始会议。", false);
    let update = state
        .project(std::slice::from_ref(&original), None)
        .unwrap();
    assert_eq!(update.units[0].source_language, "Chinese");
    assert_eq!(update.units[0].key, "c1:0");
    assert_eq!(update.units[0].start_seconds, 2.0);
    submit(&worker, update.units);
    assert_eq!(receive(&mut state, &worker, &rx).source_text, original.text);
    config.target_language = "en".into();
    config.display_mode = "translated".into();
    assert!(sync(&mut state, &worker, &config, &*factory));
    assert!(state.translations.is_empty());
    submit(&worker, state.recent_units("captions"));
    assert_eq!(receive(&mut state, &worker, &rx).text, "en:今天开始会议。");
    assert_eq!(original.text, state.units[0].text);
    worker.close();
    assert_eq!(worker.generation(), None);
}

#[test]
fn test_revised_pending_caption_drops_only_stale_translations() {
    let (worker, rx) = worker();
    let mut state = CaptionTranslationState::default();
    sync(
        &mut state,
        &worker,
        &CaptionSettings::default(),
        &*factory(),
    );
    let first = caption("pending", "今天开始", true);
    let update = state.project(&[], Some(&first)).unwrap();
    submit(&worker, update.units);
    let result = receive(&mut state, &worker, &rx);
    let update = state.project(&[], Some(&first)).unwrap();
    assert_eq!(update.removed, vec![result.key.clone()]);
    assert_eq!(state.translations, vec![result.clone()]);
    state
        .project(&[], Some(&caption("pending", "今天开始会议", true)))
        .unwrap();
    assert!(state.translations.is_empty());
    assert!(state.apply_result(&worker, result, str::to_owned).is_none());
    state
        .project(&[caption("c1", "今天开始会议。", false)], None)
        .unwrap();
    assert_eq!(state.units.len(), 1);
    assert_eq!(state.units[0].key, "c1:0");
    worker.close();
}

const WAIT: Duration = Duration::from_secs(3);

struct Slow {
    entered: mpsc::Sender<()>,
    release: parking_lot::Mutex<Option<mpsc::Receiver<()>>>,
}

impl Translator for Slow {
    fn translate(&self, text: &str, source: &str, target: &str) -> Result<String, String> {
        if let Some(release) = self.release.lock().take() {
            self.entered.send(()).unwrap();
            release.recv_timeout(WAIT).unwrap();
            Ok("old".into())
        } else {
            Echo.translate(text, source, target)
        }
    }
}

fn slow() -> (Arc<TranslatorFactory>, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let slow = Arc::new(Slow {
        entered,
        release: parking_lot::Mutex::new(Some(gate)),
    });
    (Arc::new(move |_| Ok(slow.clone())), started, release)
}

fn wait_for_worker_to_pass_old_result(
    worker: &CaptionTranslation,
    rx: &mpsc::Receiver<TranslationResult>,
) {
    // Inject a confirmed unit directly as a worker barrier. Its callback can
    // only arrive after the in-flight translation has been processed.
    let barrier = CaptionTranslation::project_units(
        &[caption("barrier", "字幕测试", false)],
        None,
        "auto",
        &[],
    )
    .unwrap();
    submit(worker, barrier.units);
    assert_eq!(rx.recv_timeout(WAIT).unwrap().key, "barrier:0");
    assert!(rx.try_recv().is_err());
}

#[test]
fn test_meeting_translation_only_runs_with_caption_view_and_drops_closed_results() {
    for mode in ["meeting", "file"] {
        let (worker, rx) = worker();
        let (slow, started, release) = slow();
        let mut state = CaptionTranslationState::default();
        let mut config = CaptionSettings {
            target_language: "ja".into(),
            ..Default::default()
        };
        sync(&mut state, &worker, &config, &*slow);
        state
            .project(&[caption("c1", "今天开始会议。", false)], None)
            .unwrap();
        assert!(!state.should_submit(mode));
        assert!(state.recent_units(mode).is_empty());
        assert!(started.try_recv().is_err());
        submit(&worker, state.watch(&worker, true, mode, "ja").unwrap());
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        let generation = worker.generation().unwrap();
        state
            .project(&[caption("c2", "继续讨论。", false)], None)
            .unwrap();
        assert_eq!(state.units.len(), 2);
        state.watch(&worker, false, mode, "ja").unwrap();
        assert_eq!(worker.generation(), Some(generation + 1));
        assert!(!state.should_submit(mode));
        release.send(()).unwrap();
        wait_for_worker_to_pass_old_result(&worker, &rx);
        assert!(state.translations.is_empty());

        config.target_language = "en".into();
        sync(&mut state, &worker, &config, &*factory());
        submit(&worker, state.watch(&worker, true, mode, "en").unwrap());
        for _ in 0..2 {
            assert_eq!(receive(&mut state, &worker, &rx).target_language, "en");
        }
        assert!(state.translations.iter().all(|r| r.text != "old"));
        assert_eq!(state.translations.len(), 2);
        worker.close();
    }
}

#[test]
fn test_slow_translation_never_blocks_asr_and_config_change_drops_old_results() {
    let (worker, rx) = worker();
    let (slow, started, release) = slow();
    let mut state = CaptionTranslationState::default();
    let mut config = CaptionSettings {
        target_language: "ja".into(),
        ..Default::default()
    };
    sync(&mut state, &worker, &config, &*slow);
    assert!(state.should_submit("captions"));
    submit(
        &worker,
        state
            .project(&[caption("first", "第一句", false)], None)
            .unwrap()
            .units,
    );
    started.recv_timeout(WAIT).unwrap();
    submit(
        &worker,
        state
            .project(&[caption("second", "第二句", false)], None)
            .unwrap()
            .units,
    );
    assert_eq!(state.units.len(), 2);
    assert!(rx.try_recv().is_err());

    config.target_language = "en".into();
    assert!(sync(&mut state, &worker, &config, &*factory()));
    submit(&worker, state.recent_units("captions"));
    release.send(()).unwrap();
    for (key, text) in [("first:0", "en:第一句"), ("second:0", "en:第二句")] {
        let result = receive(&mut state, &worker, &rx);
        assert_eq!(result.key, key);
        assert_eq!(result.target_language, "en");
        assert_eq!(result.text, text);
    }
    worker.close();
    assert!(rx.try_recv().is_err());
}

#[test]
fn test_turning_translation_off_invalidates_inflight_pending() {
    let (worker, rx) = worker();
    let (slow, started, release) = slow();
    let mut state = CaptionTranslationState::default();
    let mut config = CaptionSettings::default();
    sync(&mut state, &worker, &config, &*slow);
    let update = state
        .project(&[], Some(&caption("pending", "第一句", true)))
        .unwrap();
    submit(&worker, update.units);
    started.recv_timeout(WAIT).unwrap();

    config.enabled = false;
    assert!(sync(&mut state, &worker, &config, &*factory()));
    assert!(!state.should_submit("captions"));
    assert_eq!(state.pending_keys(), vec!["pending:0@1"]);
    release.send(()).unwrap();
    wait_for_worker_to_pass_old_result(&worker, &rx);
    assert!(state.translations.is_empty());
    worker.close();
}

#[test]
fn caption_translation_passes_clock_and_debounce_to_worker() {
    let origin = Instant::now();
    let millis = Arc::new(AtomicU64::new(0));
    let clock = millis.clone();
    let (worker, rx) = worker_with_options(TranslationWorkerOptions {
        debounce: Duration::from_millis(100),
        clock: Arc::new(move || origin + Duration::from_millis(clock.load(Ordering::SeqCst))),
        ..Default::default()
    });
    let mut state = CaptionTranslationState::default();
    sync(
        &mut state,
        &worker,
        &CaptionSettings::default(),
        &*factory(),
    );
    for (millisecond, text) in [(0, "旧暂态"), (50, "新暂态")] {
        millis.store(millisecond, Ordering::SeqCst);
        let update = state
            .project(&[], Some(&caption("pending", text, true)))
            .unwrap();
        worker.reset_pending(&state.pending_keys());
        submit(&worker, update.units);
    }
    millis.store(149, Ordering::SeqCst);
    wait_for_worker_to_pass_old_result(&worker, &rx);
    millis.store(150, Ordering::SeqCst);
    let pending = receive(&mut state, &worker, &rx);
    assert!(pending.pending);
    assert_eq!(pending.source_text, "新暂态");
    assert_eq!(pending.text, "zh:新暂态");
    worker.close();
    assert!(rx.try_recv().is_err());
}

#[test]
fn test_translation_errors_redacted_and_new_text_continues() {
    struct Failing;
    impl Translator for Failing {
        fn translate(&self, text: &str, _: &str, _: &str) -> Result<String, String> {
            if text.contains('坏') {
                Err("sk-test-fake-01 错误".into())
            } else {
                Ok("good".into())
            }
        }
    }
    let (worker, rx) = worker();
    let mut state = CaptionTranslationState::default();
    let mut config = CaptionSettings {
        target_language: "en".into(),
        ..Default::default()
    };
    sync(&mut state, &worker, &config, &|_| Ok(Arc::new(Failing)));
    let update = state
        .project(
            &[
                caption("bad", "坏句子。", false),
                caption("good", "好句子。", false),
            ],
            None,
        )
        .unwrap();
    submit(&worker, update.units);
    let result = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let result = state
        .apply_result(&worker, result, |e| {
            e.replace("sk-test-fake-01", "[redacted]")
        })
        .unwrap();
    assert_eq!(result.error, "[redacted] 错误");
    assert_eq!(state.status, result.error);
    assert_eq!(receive(&mut state, &worker, &rx).text, "good");
    assert!(state.status.is_empty());
    config.enabled = false;
    assert!(sync(&mut state, &worker, &config, &*factory()));
    assert!(state.translations.is_empty());
    assert!(!state.should_submit("captions"));
    assert!(worker.configure(None, "invalid").is_err());
    worker.close();
}

#[test]
fn full_profile_fingerprint_and_display_mode() {
    let (worker, _) = worker();
    let mut state = CaptionTranslationState::default();
    let mut config = CaptionSettings::default();
    let mut meeting = MeetingSettings::default();
    let factory = factory();
    assert!(state.sync(&worker, &config, &meeting, &*factory).unwrap());
    let generation = worker.generation();
    config.display_mode = "translated".into();
    assert!(!state.sync(&worker, &config, &meeting, &*factory).unwrap());
    assert_eq!(generation, worker.generation());
    meeting.api_profiles[0].name = "其他配置".into();
    assert!(state.sync(&worker, &config, &meeting, &*factory).unwrap());
    assert!(worker.generation() > generation);
    meeting.api_profiles[0].connection = "codex".into();
    assert!(state.sync(&worker, &config, &meeting, &*factory).unwrap());
    assert_eq!(state.status, "请为字幕翻译选择 HTTP API 配置");
    assert!(!state.should_submit("captions"));
    config.display_mode = "original".into();
    assert!(state.sync(&worker, &config, &meeting, &*factory).unwrap());
    assert!(state.status.is_empty());
    worker.close();
}

#[test]
fn recent_units_are_bounded_and_pending_queue_is_reset() {
    let (worker, rx) = worker();
    let mut state = CaptionTranslationState::default();
    sync(
        &mut state,
        &worker,
        &CaptionSettings::default(),
        &*factory(),
    );
    let confirmed = (0..10)
        .map(|n| caption(&format!("c{n}"), "原文", false))
        .collect::<Vec<_>>();
    state
        .project(&confirmed, Some(&caption("partial", "暂态", true)))
        .unwrap();
    assert_eq!(state.recent_units("captions").len(), 8);
    assert_eq!(state.recent_units("captions")[0].key, "c3:0");
    let pending = state.pending_keys();
    assert_eq!(pending, vec!["partial:0@1"]);
    worker.reset_pending(&pending);
    let generation = worker.generation().unwrap();
    let result = TranslationResult {
        key: pending[0].clone(),
        source_text: "暂态".into(),
        text: "译文".into(),
        target_language: "zh".into(),
        start_seconds: 2.0,
        pending: true,
        state: "ready".into(),
        error: String::new(),
        generation,
    };
    state.project(&[], None).unwrap();
    worker.reset_pending(&state.pending_keys());
    assert!(state.apply_result(&worker, result, str::to_owned).is_none());
    assert!(rx.try_recv().is_err());
    worker.close();
}

#[test]
fn pending_revisions_and_late_identical_results_never_reuse_a_translation() {
    let (worker, rx) = worker();
    let (slow, started, release) = slow();
    let mut state = CaptionTranslationState::default();
    sync(&mut state, &worker, &CaptionSettings::default(), &*slow);
    let first = caption("pending", "こんにちは", true);
    let original = state.project(&[], Some(&first)).unwrap().units;
    submit(&worker, original.clone());
    started.recv_timeout(WAIT).unwrap();
    for text in ["good morning", "こんにちは"] {
        let update = state
            .project(&[], Some(&caption("pending", text, true)))
            .unwrap();
        worker.reset_pending(&state.pending_keys());
        assert_ne!(update.units[0].key, original[0].key);
        submit(&worker, update.units);
    }
    release.send(()).unwrap();
    let ready = receive(&mut state, &worker, &rx);
    assert_eq!(ready.text, "zh:こんにちは");
    state.project(&[], None).unwrap();
    worker.reset_pending(&[]);
    let next = state.project(&[], Some(&first)).unwrap();
    assert_ne!(next.units[0].key, ready.key);
    assert!(state.apply_result(&worker, ready, str::to_owned).is_none());
    worker.close();
}

#[test]
fn japanese_and_english_retry_only_after_an_explicit_resubmission() {
    struct Endpoint(AtomicU64);
    impl Translator for Endpoint {
        fn translate(&self, text: &str, source: &str, target: &str) -> Result<String, String> {
            assert_eq!(target, "zh");
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err("端点暂不可用".into());
            }
            Ok(match (source, text) {
                ("ja", "こんにちは") => "你好",
                ("en", "good morning") => "早上好",
                _ => panic!(),
            }
            .into())
        }
    }
    let endpoint = Arc::new(Endpoint(AtomicU64::new(0)));
    let (worker, rx) = worker();
    let mut state = CaptionTranslationState::default();
    sync(&mut state, &worker, &CaptionSettings::default(), &{
        let endpoint = endpoint.clone();
        move |_| Ok(endpoint.clone())
    });
    for (source, text, expected) in [
        ("ja", "こんにちは", "你好"),
        ("en", "good morning", "早上好"),
    ] {
        state.observe_language(source);
        let units = state
            .project(&[caption(source, text, false)], None)
            .unwrap()
            .units;
        submit(&worker, units);
        if source == "ja" {
            assert_eq!(receive(&mut state, &worker, &rx).state, "error");
            submit(
                &worker,
                state.watch(&worker, true, "meeting", "zh").unwrap(),
            );
        }
        assert_eq!(receive(&mut state, &worker, &rx).text, expected);
    }
    assert_eq!(endpoint.0.load(Ordering::SeqCst), 3);
    worker.close();
}

#[test]
fn worker_start_failure_is_local_and_retries_identical_settings() {
    let (bad, _) = worker_with_options(TranslationWorkerOptions {
        queue_limit: 0,
        ..Default::default()
    });
    let mut state = CaptionTranslationState::default();
    let config = CaptionSettings::default();
    assert!(sync(&mut state, &bad, &config, &*factory()));
    assert!(!state.should_submit("captions"));
    assert!(!state.status.is_empty());
    let (good, _) = worker();
    assert!(sync(&mut state, &good, &config, &*factory()));
    assert!(state.should_submit("captions"));
    good.close();
}

#[test]
fn indexed_translation_results_preserve_order_and_revisions() {
    let (worker, _) = worker();
    let mut state = CaptionTranslationState::default();
    let config = CaptionSettings::default();
    sync(&mut state, &worker, &config, &*factory());
    for i in 0..4000 {
        let c = caption(&format!("k{i}"), "one", false);
        let unit = state.project(&[c], None).unwrap().units.pop().unwrap();
        let mut result = TranslationResult {
            key: unit.key.clone(),
            source_text: unit.text,
            text: "".into(),
            state: "queued".into(),
            pending: false,
            start_seconds: unit.start_seconds,
            target_language: config.target_language.clone(),
            generation: 0,
            error: String::new(),
        };
        state
            .apply_result(&worker, result.clone(), str::to_owned)
            .unwrap();
        result.state = "ready".into();
        state.apply_result(&worker, result, str::to_owned).unwrap();
        assert_eq!(state.result_for(&unit.key).unwrap().state, "ready");
        assert_eq!(state.translations[i].key, unit.key);
    }
    assert_eq!(state.recent_units("captions").len(), 8);
    state.begin(&worker, "en", "zh").unwrap();
    assert!(state.result_for("k0:0").is_none());
    worker.close();
}
