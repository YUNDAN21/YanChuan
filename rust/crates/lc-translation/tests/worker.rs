use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lc_translation::{
    TranslationResult, TranslationUnit, TranslationWorker, TranslationWorkerOptions, Translator,
};

const TIMEOUT: Duration = Duration::from_secs(5);

struct FakeTranslator<F>(F);

impl<F> Translator for FakeTranslator<F>
where
    F: Fn(&str, &str, &str) -> Result<String, String> + Send + Sync,
{
    fn translate(&self, text: &str, source: &str, target: &str) -> Result<String, String> {
        (self.0)(text, source, target)
    }
}

fn translator(
    translate: impl Fn(&str, &str, &str) -> Result<String, String> + Send + Sync + 'static,
) -> Arc<dyn Translator> {
    Arc::new(FakeTranslator(translate))
}

fn echo(text: &str, _source: &str, target: &str) -> Result<String, String> {
    Ok(format!("{target}:{text}"))
}

fn observed(
    translator: Arc<dyn Translator>,
    options: TranslationWorkerOptions,
) -> (TranslationWorker, Receiver<TranslationResult>) {
    let (send, results) = mpsc::channel();
    let worker = TranslationWorker::new(
        translator,
        "zh",
        Arc::new(move |update| {
            let _ = send.send(update);
        }),
        options,
    )
    .unwrap();
    (worker, results)
}

fn unit(key: &str, text: &str, pending: bool) -> TranslationUnit {
    TranslationUnit {
        key: key.into(),
        text: text.into(),
        start_seconds: 0.0,
        source_language: "auto".into(),
        pending,
    }
}

fn receive<T>(receiver: &Receiver<T>) -> T {
    receiver
        .recv_timeout(TIMEOUT)
        .expect("expected worker update")
}

struct Gate {
    entered: Receiver<()>,
    release: Sender<()>,
}

fn gated_translator(blocked_text: &'static str) -> (Arc<dyn Translator>, Gate) {
    let (entered_send, entered) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    let translator = translator(move |text, source, target| {
        if text == blocked_text {
            let _ = entered_send.send(());
            released
                .lock()
                .unwrap()
                .recv_timeout(TIMEOUT)
                .map_err(|error| error.to_string())?;
        }
        echo(text, source, target)
    });
    (translator, Gate { entered, release })
}

#[test]
fn test_partial_coalescing_cache_and_confirmation_reuse() {
    let calls = Arc::new(AtomicUsize::new(0));
    let elapsed = Arc::new(AtomicU64::new(0));
    let origin = Instant::now();
    let (worker, results) = observed(
        translator({
            let calls = Arc::clone(&calls);
            move |text, source, target| {
                if text != "fence" {
                    calls.fetch_add(1, Ordering::Relaxed);
                }
                echo(text, source, target)
            }
        }),
        TranslationWorkerOptions {
            debounce: Duration::from_millis(100),
            clock: Arc::new({
                let elapsed = Arc::clone(&elapsed);
                move || origin + Duration::from_millis(elapsed.load(Ordering::Relaxed))
            }),
            ..Default::default()
        },
    );

    worker.submit(unit("pending", "old", true));
    elapsed.store(50, Ordering::Relaxed);
    worker.submit(unit("pending", "new", true));
    elapsed.store(100, Ordering::Relaxed);
    worker.submit(unit("fence", "fence", false));
    assert_eq!(receive(&results).key, "fence");
    elapsed.store(150, Ordering::Relaxed);
    let pending = receive(&results);
    assert_eq!(pending.source_text, "new");
    assert!(pending.pending);

    worker.reset_pending(&[]);
    worker.submit(unit("final", "new", false));
    let confirmed = receive(&results);
    assert_eq!(confirmed.key, "final");
    assert!(!confirmed.pending);
    assert_eq!(confirmed.text, "zh:new");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    worker.close(true);
}

#[test]
fn test_stale_inflight_revision_and_language_switch_never_publish() {
    let (slow, gate) = gated_translator("old");
    let (worker, results) = observed(slow, TranslationWorkerOptions::default());
    worker.submit(unit("a", "old", false));
    receive(&gate.entered);
    let new_generation = worker.configure(Some(translator(echo)), "ja").unwrap();
    assert_eq!(new_generation, 1);
    worker.submit(unit("a", "new", false));
    gate.release.send(()).unwrap();

    let result = receive(&results);
    assert_eq!(result.target_language, "ja");
    assert_eq!(result.text, "ja:new");
    assert_eq!(result.generation, worker.generation());
    worker.close(true);
    assert!(results.try_recv().is_err());
}

#[test]
fn test_failure_then_next_subtitle_succeeds() {
    let (worker, results) = observed(
        translator(|text, _, _| match text {
            "bad" => Err("service error".into()),
            "blank" => Ok("\u{001c}\u{3000}".into()),
            _ => Ok("\u{3000}good\n".into()),
        }),
        TranslationWorkerOptions::default(),
    );
    worker.submit(unit("a", "bad", false));
    worker.submit(unit("b", "ok", false));
    worker.submit(unit("c", "blank", false));
    worker.submit(unit("d", "ok", false));

    let failure = receive(&results);
    assert_eq!(failure.state, "error");
    assert_eq!(failure.error, "service error");
    assert!(failure.text.is_empty());
    let success = receive(&results);
    assert_eq!(success.state, "ready");
    assert_eq!(success.text, "good");
    assert!(success.error.is_empty());
    let empty = receive(&results);
    assert_eq!(empty.state, "error");
    assert_eq!(empty.error, "翻译服务返回空内容");
    assert_eq!(receive(&results).state, "ready");
    worker.close(true);
}

#[test]
fn test_bounded_backlog_prioritizes_new_content_and_keeps_source_keys() {
    for options in [
        TranslationWorkerOptions {
            queue_limit: 2,
            ..Default::default()
        },
        TranslationWorkerOptions::default(),
    ] {
        let limit = options.queue_limit;
        let (slow, gate) = gated_translator("first");
        let (worker, results) = observed(slow, options);
        worker.submit(unit("0", "first", false));
        receive(&gate.entered);
        for index in 1..=limit + 3 {
            let key = index.to_string();
            let mut entry = unit(&key, &key, false);
            entry.start_seconds = index as f64;
            worker.submit(entry);
        }
        for index in 1..=3 {
            let skipped = receive(&results);
            assert_eq!(skipped.key, index.to_string());
            assert_eq!(skipped.source_text, skipped.key);
            assert_eq!(skipped.start_seconds, index as f64);
            assert_eq!(skipped.state, "skipped");
            assert_eq!(skipped.error, "翻译积压，已优先处理较新的字幕");
        }
        assert!(results.try_recv().is_err());
        gate.release.send(()).unwrap();
        for key in std::iter::once(0).chain(4..=limit + 3) {
            let ready = receive(&results);
            assert_eq!(ready.state, "ready");
            assert_eq!(ready.key, key.to_string());
        }
        worker.close(true);
    }
}

#[test]
fn test_retired_pending_request_cannot_publish() {
    let (slow, gate) = gated_translator("before");
    let (worker, results) = observed(
        slow,
        TranslationWorkerOptions {
            debounce: Duration::ZERO,
            ..Default::default()
        },
    );
    worker.submit(unit("pending", "before", true));
    receive(&gate.entered);
    worker.reset_pending(&[]);
    worker.submit(unit("fence", "fence", false));
    gate.release.send(()).unwrap();

    assert_eq!(receive(&results).key, "fence");
    worker.close(true);
    assert!(results.try_recv().is_err());
}

#[test]
fn same_generation_inflight_revision_cannot_publish() {
    let (slow, gate) = gated_translator("old");
    let (worker, results) = observed(slow, TranslationWorkerOptions::default());
    worker.submit(unit("a", "old", false));
    receive(&gate.entered);
    worker.submit(unit("a", "new", false));
    gate.release.send(()).unwrap();
    let result = receive(&results);
    assert_eq!(result.source_text, "new");
    assert_eq!(result.generation, 0);
    worker.close(true);
    assert!(results.try_recv().is_err());
}

#[test]
fn confirmed_cache_keeps_512_insertions_and_resets_with_same_translator() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (worker, results) = observed(
        translator({
            let calls = Arc::clone(&calls);
            move |text, source, target| {
                calls.fetch_add(1, Ordering::Relaxed);
                echo(text, source, target)
            }
        }),
        TranslationWorkerOptions::default(),
    );
    for index in 0..512 {
        let text = index.to_string();
        worker.submit(unit(&text, &text, false));
        assert_eq!(receive(&results).key, text);
    }
    worker.submit(unit("cached", "0", false));
    assert_eq!(receive(&results).text, "zh:0");
    assert_eq!(calls.load(Ordering::Relaxed), 512);

    let mut different_source = unit("different-source", "0", false);
    different_source.source_language = "en".into();
    worker.submit(different_source);
    assert_eq!(receive(&results).text, "zh:0");
    assert_eq!(calls.load(Ordering::Relaxed), 513);
    worker.submit(unit("evicted", "0", false));
    assert_eq!(receive(&results).text, "zh:0");
    assert_eq!(calls.load(Ordering::Relaxed), 514);

    assert_eq!(
        worker.configure(None, "fr").unwrap_err(),
        "不支持的翻译语言"
    );
    assert_eq!(worker.generation(), 0);
    assert_eq!(worker.configure(None, "ja").unwrap(), 1);
    worker.submit(unit("evicted", "0", false));
    let reset = receive(&results);
    assert_eq!((reset.text.as_str(), reset.generation), ("ja:0", 1));
    assert_eq!(calls.load(Ordering::Relaxed), 515);
    worker.close(true);
}

#[test]
fn close_discards_queued_and_inflight_work_and_allows_a_later_join() {
    let (slow, gate) = gated_translator("blocked");
    let (worker, results) = observed(slow, TranslationWorkerOptions::default());
    worker.submit(unit("blocked", "blocked", false));
    receive(&gate.entered);
    worker.submit(unit("queued", "queued", false));
    worker.close(false);
    worker.submit(unit("closed", "closed", false));
    gate.release.send(()).unwrap();
    worker.close(true);
    worker.close(true);
    assert!(results.try_recv().is_err());
}

#[test]
fn translator_panic_emits_error_and_next_subtitle_succeeds() {
    let (worker, results) = observed(
        translator(|text, source, target| {
            if text == "panic" {
                panic!("fixture panic");
            }
            echo(text, source, target)
        }),
        TranslationWorkerOptions::default(),
    );
    worker.submit(unit("bad", "panic", false));
    worker.submit(unit("good", "next", false));
    let failed = receive(&results);
    assert_eq!(failed.key, "bad");
    assert_eq!(failed.state, "error");
    assert_eq!(failed.error, "翻译任务执行失败，请重试");
    assert!(failed.text.is_empty());
    let good = receive(&results);
    assert_eq!(good.key, "good");
    assert_eq!(good.state, "ready");
    assert_eq!(good.text, "zh:next");
    worker.close(true);
}

#[test]
fn rejects_invalid_constructor_options() {
    for (target, queue_limit) in [("xx", 32), ("zh", 0)] {
        let result = TranslationWorker::new(
            translator(echo),
            target,
            Arc::new(|_| {}),
            TranslationWorkerOptions {
                queue_limit,
                ..Default::default()
            },
        );
        assert_eq!(result.err().unwrap(), "翻译语言或队列预算无效");
    }
}

#[test]
fn ready_pending_and_confirmed_alternate_without_starvation() {
    let (slow, gate) = gated_translator("fence");
    let base = Instant::now();
    let elapsed = Arc::new(AtomicU64::new(0));
    let clock = elapsed.clone();
    let (worker, results) = observed(
        slow,
        TranslationWorkerOptions {
            debounce: Duration::from_millis(100),
            clock: Arc::new(move || base + Duration::from_millis(clock.load(Ordering::Acquire))),
            ..Default::default()
        },
    );
    worker.submit(unit("fence", "fence", false));
    receive(&gate.entered);
    for key in ["p1", "p2", "p3"] {
        worker.submit(unit(key, key, true));
    }
    for key in ["c1", "c2", "c3"] {
        worker.submit(unit(key, key, false));
    }
    elapsed.store(100, Ordering::Release);
    gate.release.send(()).unwrap();
    let keys = (0..7).map(|_| receive(&results).key).collect::<Vec<_>>();
    assert_eq!(keys, ["fence", "p3", "c1", "p2", "c2", "p1", "c3"]);
    worker.close(true);
}

#[test]
fn retire_only_stale_inflight_and_queued_cues() {
    let (api, gate) = gated_translator("old");
    let (worker, results) = observed(api, TranslationWorkerOptions::default());
    worker.submit(unit("abc", "old", false));
    receive(&gate.entered);
    worker.submit(unit("def", "obsolete", false));
    worker.submit(unit("keep", "unchanged", false));
    worker.retire(&["abc".into(), "def".into()]);
    worker.submit(unit("new", "replacement", false));
    gate.release.send(()).unwrap();
    assert_eq!(receive(&results).key, "keep");
    assert_eq!(receive(&results).key, "new");
    worker.close(true);
    assert!(results.try_recv().is_err());
}

#[test]
fn close_is_bounded_even_when_provider_ignores_cancellation() {
    let (entered, wait) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (worker, rx) = observed(
        translator(move |_, _, _| {
            entered.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
            Ok("late".into())
        }),
        Default::default(),
    );
    worker.submit(unit("x", "x", false));
    receive(&wait);
    let start = Instant::now();
    worker.close(true);
    assert!(start.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
    worker.close(true);
    assert!(rx.try_recv().is_err());
}
