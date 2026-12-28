mod common;
#[path = "support/golden.rs"]
mod golden;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::worker::{SummaryClient, SummaryUpdate, SummaryWorker, SummaryWorkerOptions};
use lc_meetings::{MeetingError, MeetingStore, Result, TranscriptEntry};

const WAIT: Duration = Duration::from_secs(4);
const KEY: &str = "sk-test-fake-01";

struct Client<F> {
    model: &'static str,
    summarize: F,
}

impl<F> SummaryClient for Client<F>
where
    F: Fn(&str, &[TranscriptEntry], &str) -> Result<String> + Send + Sync,
{
    fn model(&self) -> &str {
        self.model
    }

    fn redact(&self, message: &str) -> String {
        message.replace(KEY, "[redacted]")
    }

    fn summarize(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous: &str,
    ) -> Result<String> {
        (self.summarize)(title, entries, previous)
    }
}

fn client(
    model: &'static str,
    summarize: impl Fn(&str, &[TranscriptEntry], &str) -> Result<String> + Send + Sync + 'static,
) -> Arc<dyn SummaryClient> {
    Arc::new(Client { model, summarize })
}

fn worker(
    store: &Arc<MeetingStore>,
    client: Arc<dyn SummaryClient>,
    options: SummaryWorkerOptions,
) -> (SummaryWorker, mpsc::Receiver<SummaryUpdate>) {
    let (send, receive) = mpsc::channel();
    let worker = SummaryWorker::new(
        store.clone(),
        client,
        options,
        Arc::new(move |update| {
            let _ = send.send(update);
        }),
    )
    .unwrap();
    (worker, receive)
}

fn manual() -> SummaryWorkerOptions {
    SummaryWorkerOptions {
        automatic: false,
        ..SummaryWorkerOptions::default()
    }
}

fn meeting() -> (common::TestDir, Arc<MeetingStore>) {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "周会").unwrap();
    (dir, Arc::new(store))
}

fn append(store: &MeetingStore, key: &str, text: &str) -> TranscriptEntry {
    store.append(key, 0.0, 3.0, text).unwrap().unwrap()
}

fn cursor(store: &MeetingStore) -> i64 {
    store.metadata().unwrap().summary_cursor
}

fn wait_for(condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < WAIT, "meeting worker timeout");
        thread::sleep(Duration::from_millis(5));
    }
}

fn ids(entries: &[TranscriptEntry]) -> Vec<i64> {
    entries.iter().map(|entry| entry.id).collect()
}

#[test]
fn test_interval_does_not_summarize_silence_and_end_drains_tail() {
    let (_dir, store) = meeting();
    let base = Instant::now();
    let elapsed = Arc::new(AtomicU64::new(0));
    let clock = elapsed.clone();
    let (send, calls) = mpsc::channel();
    let (worker, _) = worker(
        &store,
        client("test", move |_, entries, _| {
            send.send(ids(entries)).unwrap();
            Ok("总结".into())
        }),
        SummaryWorkerOptions {
            interval: Duration::from_secs(60),
            clock: Arc::new(move || base + Duration::from_secs(clock.load(Ordering::Acquire))),
            ..SummaryWorkerOptions::default()
        },
    );
    worker.start().unwrap();
    elapsed.store(61, Ordering::Release);
    assert!(!worker.tick().unwrap());
    assert!(!worker.request().unwrap());
    let entry = append(&store, "initial", "新的讨论");
    assert!(calls.try_recv().is_err());
    elapsed.store(122, Ordering::Release);
    worker.tick().unwrap();
    wait_for(|| cursor(&store) == entry.id);
    let tail = append(&store, "tail", "结束前的待办");
    worker.close(true);
    assert!(worker.wait(Some(WAIT)));
    assert!(!worker.running());
    assert_eq!(
        calls.try_iter().collect::<Vec<_>>(),
        [vec![entry.id], vec![tail.id]]
    );
}

#[test]
fn test_slow_summary_does_not_block_ingest_and_coalesces_requests() {
    let (_dir, store) = meeting();
    let first = append(&store, "0", "第一段");
    let (send, calls) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let blocked = std::sync::Mutex::new(blocked);
    let (worker, events) = worker(
        &store,
        client("test", move |_, entries, _| {
            send.send(ids(entries)).unwrap();
            if entries[0].id == first.id {
                blocked.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
            Ok("阶段总结".into())
        }),
        manual(),
    );
    // A request can be pending before the worker starts and still be idle.
    assert!(worker.request().unwrap());
    assert!(worker.is_pending());
    assert!(!worker.is_busy());
    assert!(!worker.running());
    worker.start().unwrap();
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), [first.id]);
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    assert!(worker.running() && worker.is_pending() && worker.is_busy());
    assert!(worker.request().unwrap());
    let second = append(&store, "1", "模型仍在总结时继续写入");
    assert!(worker.request().unwrap());
    assert!(worker.request().unwrap());
    // A manual close preserves queued work and does not add a later tail.
    append(&store, "2", "留待下一次");
    worker.close(false);
    release.send(()).unwrap();
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(calls.try_iter().collect::<Vec<_>>(), [vec![second.id]]);
    assert_eq!(cursor(&store), second.id);
    assert_eq!(store.entries(0, None).unwrap().len(), 3);
    assert!(!worker.is_pending() && !worker.is_busy());
}

#[test]
fn test_client_change_keeps_current_task_consistent_and_applies_to_next_task() {
    let (_dir, store) = meeting();
    let first = append(&store, "a", "第一段内容");
    let second = append(&store, "b", "第二段内容");
    let (send, calls) = mpsc::channel();
    let old = send.clone();
    let (release, blocked) = mpsc::channel();
    let blocked = std::sync::Mutex::new(blocked);
    let (worker, _events) = worker(
        &store,
        client("old", move |_, batch, previous| {
            old.send(("old", ids(batch), previous.to_owned())).unwrap();
            if batch[0].id == first.id {
                blocked.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
            Ok("旧提示词的结果".into())
        }),
        SummaryWorkerOptions {
            max_chars: 30,
            ..manual()
        },
    );
    worker.start().unwrap();
    assert!(worker.request().unwrap());
    assert_eq!(
        calls.recv_timeout(WAIT).unwrap(),
        ("old", vec![first.id], String::new())
    );
    worker.set_client(client("new", move |_, batch, previous| {
        send.send(("new", ids(batch), previous.to_owned())).unwrap();
        Ok("新提示词的结果".into())
    }));
    let third = append(&store, "c", "第三段内容");
    assert!(worker.request().unwrap());
    release.send(()).unwrap();
    worker.close(false);
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(
        calls.try_iter().collect::<Vec<_>>(),
        [
            ("old", vec![second.id], "旧提示词的结果".into()),
            ("new", vec![third.id], "旧提示词的结果".into()),
        ]
    );
    assert_eq!(cursor(&store), third.id);
    let models: Vec<_> = store
        .summaries()
        .unwrap()
        .into_iter()
        .map(|summary| summary.model)
        .collect();
    assert_eq!(models, ["old", "old", "new"]);
}

#[test]
fn test_failure_does_not_advance_cursor_and_can_retry_after_reopen() {
    let (_dir, store) = meeting();
    append(&store, "0", "必须保留");
    let (failed, events) = worker(
        &store,
        client("failed", |_, _, _| {
            Err(MeetingError::new(
                "summary_error",
                format!("service failed: {KEY}"),
            ))
        }),
        manual(),
    );
    failed.start().unwrap();
    assert!(failed.request().unwrap());
    wait_for(|| !failed.last_error().is_empty());
    failed.close(false);
    assert!(failed.wait(Some(WAIT)));
    assert_eq!(cursor(&store), 0);
    assert_eq!(store.entries(0, None).unwrap().len(), 1);
    assert_eq!(failed.last_error(), "service failed: [redacted]");
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [
            SummaryUpdate::Busy(true),
            SummaryUpdate::Error(failed.last_error()),
            SummaryUpdate::Busy(false),
        ]
    );
    assert_eq!(
        store.summary_errors().unwrap()[0].message,
        failed.last_error()
    );
    let path = store.directory().to_owned();
    store.close().unwrap();
    let reopened = Arc::new(MeetingStore::open(&path).unwrap());
    let (retry, _) = worker(
        &reopened,
        client("retry", |_, _, _| Ok("恢复成功".into())),
        manual(),
    );
    retry.start().unwrap();
    retry.close(true);
    assert!(retry.wait(Some(WAIT)));
    assert_eq!(cursor(&reopened), 1);
    assert_eq!(reopened.summaries().unwrap()[0].text, "恢复成功");
}

#[test]
fn test_long_backlog_is_processed_in_bounded_nonoverlapping_requests() {
    let (_dir, store) = meeting();
    for index in 0..8 {
        append(&store, &index.to_string(), &"待总结内容".repeat(6));
    }
    let (send, calls) = mpsc::channel();
    let (worker, _) = worker(
        &store,
        client("test", move |_, entries, _| {
            let chars = entries
                .iter()
                .map(|entry| entry.markdown().chars().count())
                .sum::<usize>();
            send.send((ids(entries), chars)).unwrap();
            Ok("已总结当前小段".into())
        }),
        SummaryWorkerOptions {
            max_chars: 100,
            ..manual()
        },
    );
    worker.start().unwrap();
    worker.close(true);
    assert!(worker.wait(Some(WAIT)));
    let calls = calls.try_iter().collect::<Vec<_>>();
    assert!(calls.len() > 1);
    assert!(calls.iter().all(|(_, size)| *size <= 100));
    assert!(calls.into_iter().flat_map(|(batch, _)| batch).eq(1..=8));
    assert_eq!(cursor(&store), store.last_entry().unwrap());
}

#[test]
fn summary_batch_codepoint_budget_matches_python_and_rejects_oversized_entry() {
    let fixture = golden::load("lc-meetings", "codepoint_budgets.json");
    for id in ["summary-batch-exact", "summary-batch-over"] {
        let (_dir, store) = meeting();
        let case = golden::case(&fixture, id);
        let entries: Vec<TranscriptEntry> =
            serde_json::from_value(case["entries"].clone()).unwrap();
        for entry in entries {
            assert_eq!(
                store
                    .append(
                        &entry.source_key,
                        entry.start_seconds,
                        entry.end_seconds,
                        &entry.text
                    )
                    .unwrap(),
                Some(entry)
            );
        }
        let (send, calls) = mpsc::channel();
        let (worker, _) = worker(
            &store,
            client("test", move |_, batch, _| {
                send.send(ids(batch)).unwrap();
                Ok("已总结".into())
            }),
            manual(),
        );
        worker.start().unwrap();
        worker.close(true);
        assert!(worker.wait(Some(WAIT)));
        let through = case["through"].as_i64().unwrap();
        if let Some(error) = case["error"].as_str() {
            assert!(calls.try_recv().is_err());
            assert_eq!(worker.last_error(), error);
            assert_eq!(cursor(&store), 0);
        } else {
            let selected: Vec<i64> = serde_json::from_value(case["selected"].clone()).unwrap();
            assert_eq!(calls.try_recv().unwrap(), selected);
            assert_eq!(calls.try_recv().unwrap(), [through]);
            assert!(calls.try_recv().is_err());
            assert_eq!(cursor(&store), through);
        }
    }
}

#[test]
fn abandonment_drops_queued_work_and_prohibits_late_commits() {
    let (_dir, store) = meeting();
    append(&store, "a", "第一段内容");
    let (entered, started) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let blocked = std::sync::Mutex::new(blocked);
    let (worker, events) = worker(
        &store,
        client("test", move |_, _, _| {
            entered.send(()).unwrap();
            blocked.lock().unwrap().recv_timeout(WAIT).unwrap();
            Ok("迟到结果".into())
        }),
        manual(),
    );
    worker.start().unwrap();
    worker.request().unwrap();
    started.recv_timeout(WAIT).unwrap();
    append(&store, "b", "第二段内容");
    worker.request().unwrap();
    worker.abandon();
    assert!(!worker.request().unwrap());
    assert!(!worker.wait(Some(Duration::from_millis(10))));
    release.send(()).unwrap();
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(cursor(&store), 0);
    assert!(store.summaries().unwrap().is_empty());
    assert!(store.summary_errors().unwrap().is_empty());
    assert!(worker.last_error().is_empty());
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [SummaryUpdate::Busy(true), SummaryUpdate::Busy(false)]
    );
    assert!(started.try_recv().is_err());
}

#[test]
fn failure_keeps_prior_batch_and_success_clears_last_error() {
    let (_dir, store) = meeting();
    let first = append(&store, "a", "第一段内容");
    let second = append(&store, "b", "第二段内容");
    let (worker, events) = worker(
        &store,
        client("test", move |_, batch, _| {
            if batch[0].id == first.id {
                Ok("先保存".into())
            } else {
                Err(MeetingError::new("summary_error", "暂时失败"))
            }
        }),
        SummaryWorkerOptions {
            max_chars: 30,
            ..manual()
        },
    );
    worker.start().unwrap();
    worker.request().unwrap();
    wait_for(|| !worker.is_pending());
    assert_eq!(cursor(&store), first.id);
    assert_eq!(worker.last_error(), "暂时失败");
    worker.set_client(client("retry", |_, _, previous| {
        assert_eq!(previous, "先保存");
        Ok("重试成功".into())
    }));
    worker.request().unwrap();
    worker.close(false);
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(cursor(&store), second.id);
    assert_eq!(store.summaries().unwrap().len(), 2);
    assert_eq!(store.summary_errors().unwrap().len(), 1);
    assert!(worker.last_error().is_empty());
    assert!(
        events
            .try_iter()
            .any(|event| event == SummaryUpdate::Error("暂时失败".into()))
    );
}

#[test]
fn export_failure_follows_a_committed_summary_and_can_be_retried() {
    let (_dir, store) = meeting();
    let entry = append(&store, "a", "需要总结");
    let export = store.directory().join("summaries.md");
    std::fs::remove_file(&export).unwrap();
    std::fs::create_dir(&export).unwrap();
    let (worker, events) = worker(
        &store,
        client("test", |_, _, _| Ok("总结正文".into())),
        manual(),
    );
    worker.start().unwrap();
    worker.close(true);
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(cursor(&store), entry.id);
    let summary = store.last_summary().unwrap().unwrap();
    let error = store.export_error();
    assert!(!error.is_empty());
    assert!(worker.last_error().is_empty());
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [
            SummaryUpdate::Busy(true),
            SummaryUpdate::Summary(summary),
            SummaryUpdate::Export(error),
            SummaryUpdate::Busy(false),
        ]
    );
    std::fs::remove_dir(&export).unwrap();
    assert!(store.retry_export());
    assert!(store.export_error().is_empty());
    assert_eq!(cursor(&store), entry.id);
}

#[test]
fn a_reopened_meeting_can_request_work_while_its_worker_is_draining() {
    let (_dir, store) = meeting();
    let first = append(&store, "a", "第一段内容");
    let (send, calls) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let blocked = std::sync::Mutex::new(blocked);
    let (worker, _) = worker(
        &store,
        client("test", move |_, entries, _| {
            send.send(ids(entries)).unwrap();
            if entries[0].id == first.id {
                blocked.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
            Ok("阶段总结".into())
        }),
        manual(),
    );
    worker.start().unwrap();
    assert!(worker.request().unwrap());
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), [first.id]);
    worker.close(false);
    assert!(worker.request().unwrap());
    let next = append(&store, "b", "重开后补充");
    assert!(worker.request().unwrap());
    release.send(()).unwrap();
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(calls.try_iter().collect::<Vec<_>>(), [vec![next.id]]);
    assert_eq!(cursor(&store), next.id);
    append(&store, "c", "留给下一个 worker");
    assert!(!worker.request().unwrap());
    assert!(!worker.is_pending());
}

#[test]
fn client_panic_clears_busy_without_advancing_and_can_retry() {
    let (_dir, store) = meeting();
    let entry = append(&store, "panic", "待总结");
    let (worker, events) = worker(
        &store,
        client("test", |_, _, _| panic!("fixture panic")),
        manual(),
    );
    worker.start().unwrap();
    assert!(worker.request().unwrap());
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Error("总结任务执行失败，请重试".into())
    );
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(false)
    );
    assert_eq!(cursor(&store), 0);
    assert!(!worker.is_busy());
    assert!(!worker.is_pending());
    assert!(worker.running());
    assert_eq!(worker.last_error(), "总结任务执行失败，请重试");
    assert_eq!(
        store.summary_errors().unwrap()[0].message,
        worker.last_error()
    );
    worker.set_client(client("test", |_, _, _| Ok("总结".into())));
    assert!(worker.request().unwrap());
    worker.close(false);
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(cursor(&store), entry.id);
    assert!(worker.last_error().is_empty());
}

#[test]
fn configure_resets_tick_and_validates_zero_interval() {
    let (_dir, store) = meeting();
    let entry = append(&store, "configure", "待总结");
    let base = Instant::now();
    let elapsed = Arc::new(AtomicU64::new(0));
    let clock = elapsed.clone();
    let client = client("test", |_, _, _| Ok("总结".into()));
    let invalid = SummaryWorker::new(
        store.clone(),
        client.clone(),
        SummaryWorkerOptions {
            interval: Duration::ZERO,
            ..manual()
        },
        Arc::new(|_| {}),
    );
    assert_eq!(invalid.err().unwrap().message, "总结间隔必须为有限正数");
    let (worker, _) = worker(
        &store,
        client,
        SummaryWorkerOptions {
            interval: Duration::from_secs(10),
            automatic: false,
            clock: Arc::new(move || base + Duration::from_secs(clock.load(Ordering::Acquire))),
            ..Default::default()
        },
    );
    elapsed.store(100, Ordering::Release);
    assert!(!worker.tick().unwrap());
    worker.configure(Duration::from_secs(20), true).unwrap();
    elapsed.store(119, Ordering::Release);
    assert!(!worker.tick().unwrap());
    assert_eq!(
        worker.configure(Duration::ZERO, false).unwrap_err().message,
        "总结间隔必须为有限正数"
    );
    elapsed.store(120, Ordering::Release);
    assert!(worker.tick().unwrap());
    worker.configure(Duration::from_secs(20), false).unwrap();
    append(&store, "manual-tail", "未自动总结");
    elapsed.store(300, Ordering::Release);
    assert!(!worker.tick().unwrap());
    worker.start().unwrap();
    worker.close(false);
    assert!(worker.wait(Some(WAIT)));
    assert_eq!(cursor(&store), entry.id);
}

#[test]
fn resume_while_draining_restarts_the_automatic_timer() {
    let (_dir, store) = meeting();
    let base = Instant::now();
    let elapsed = Arc::new(AtomicU64::new(0));
    let clock = elapsed.clone();
    let first = append(&store, "a", "第一段内容");
    let (send, calls) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let blocked = std::sync::Mutex::new(blocked);
    let (worker, _) = worker(
        &store,
        client("test", move |_, entries, _| {
            send.send(ids(entries)).unwrap();
            if entries[0].id == first.id {
                blocked.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
            Ok("阶段总结".into())
        }),
        SummaryWorkerOptions {
            clock: Arc::new(move || base + Duration::from_secs(clock.load(Ordering::Acquire))),
            ..manual()
        },
    );
    worker.start().unwrap();
    assert!(worker.request().unwrap());
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), [first.id]);
    worker.close(true);
    assert!(worker.resume_automatic(Duration::from_secs(60)).unwrap());
    release.send(()).unwrap();
    wait_for(|| cursor(&store) == first.id);
    for n in 1..=2 {
        let next = append(&store, &format!("after-{n}"), "继续转写");
        elapsed.store(60 * n, Ordering::Release);
        worker.tick().unwrap();
        assert_eq!(calls.recv_timeout(WAIT).unwrap(), [next.id]);
        wait_for(|| cursor(&store) == next.id);
    }
    worker.close(false);
    assert!(worker.wait(Some(WAIT)));
    assert!(!worker.resume_automatic(Duration::from_secs(60)).unwrap());
}
