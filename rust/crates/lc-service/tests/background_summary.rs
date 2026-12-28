mod support;

use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::{
    MeetingStore, TranscriptEntry,
    worker::{SummaryClient, SummaryObserver, SummaryUpdate},
};
use lc_service::{MeetingSettings, SummaryManager, summaries::DesktopSummaryManager};
use support::Scratch;

const WAIT: Duration = Duration::from_secs(4);

struct Gated {
    entered: mpsc::Sender<String>,
    release: parking_lot::Mutex<mpsc::Receiver<()>>,
}
impl SummaryClient for Gated {
    fn model(&self) -> &str {
        "fixture"
    }
    fn summarize(
        &self,
        title: &str,
        _: &[TranscriptEntry],
        _: &str,
    ) -> lc_meetings::Result<String> {
        self.entered.send(title.into()).unwrap();
        self.release.lock().recv_timeout(WAIT).unwrap();
        Ok(format!("{title} 总结"))
    }
}

struct Fast;
impl SummaryClient for Fast {
    fn model(&self) -> &str {
        "replacement"
    }
    fn summarize(
        &self,
        title: &str,
        _: &[TranscriptEntry],
        _: &str,
    ) -> lc_meetings::Result<String> {
        Ok(format!("{title} 新总结"))
    }
}

fn manager() -> (
    DesktopSummaryManager,
    mpsc::Receiver<String>,
    mpsc::Sender<()>,
) {
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let client = Arc::new(Gated {
        entered,
        release: parking_lot::Mutex::new(gate),
    });
    (
        DesktopSummaryManager::new(Arc::new(move |_| Ok(client.clone()))),
        started,
        release,
    )
}

fn meeting(root: &Scratch, title: &str) -> Arc<MeetingStore> {
    let store = Arc::new(MeetingStore::create(root.path(), title).unwrap());
    store.append("a", 0.0, 2.0, "会议内容。").unwrap();
    store
}

fn observer() -> (Arc<SummaryObserver>, mpsc::Receiver<SummaryUpdate>) {
    let (tx, rx) = mpsc::channel();
    (
        Arc::new(move |update| {
            let _ = tx.send(update);
        }),
        rx,
    )
}

fn wait(condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < WAIT);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn test_next_meeting_starts_while_previous_summary_drains() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let first = meeting(&root, "第一场");
    let second = meeting(&root, "第二场");
    let settings = MeetingSettings::default();
    let (first_observer, first_events) = observer();
    manager
        .ensure_worker(first.clone(), &settings, false, first_observer)
        .unwrap();
    assert!(manager.request().unwrap());
    assert_eq!(entered.recv_timeout(WAIT).unwrap(), "第一场");
    assert_eq!(
        first_events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    assert!(manager.retire(Some(first.clone())).unwrap());
    let (second_observer, second_events) = observer();
    manager
        .ensure_worker(second.clone(), &settings, false, second_observer)
        .unwrap();
    assert!(!manager.is_pending());
    assert!(manager.has_running_worker());
    assert!(!manager.is_busy());
    release.send(()).unwrap();
    wait(|| first.metadata().is_err());
    assert!(first_events.try_recv().is_err());
    assert!(second_events.try_recv().is_err());
    assert!(second.summaries().unwrap().is_empty());
    let reopened = MeetingStore::open(first.directory()).unwrap();
    assert_eq!(reopened.summaries().unwrap()[0].text, "第一场 总结");
    reopened.close().unwrap();
    manager.retire(Some(second)).unwrap();
    manager.shutdown(WAIT).unwrap();
}

#[test]
fn test_reopening_a_draining_meeting_resumes_its_summary_and_gates_updates() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let first = meeting(&root, "第一场");
    let (observer, events) = observer();
    manager
        .ensure_worker(first.clone(), &MeetingSettings::default(), false, observer)
        .unwrap();
    manager.request().unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    assert!(manager.retire(Some(first.clone())).unwrap());
    let resumed = manager
        .resume_background(first.directory())
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&resumed, &first));
    assert!(manager.is_pending());
    // During the service's meeting.loaded snapshot, callbacks must remain buffered.
    release.send(()).unwrap();
    wait(|| !manager.has_running_worker());
    assert!(events.try_recv().is_err());
    manager.resume_updates(&resumed);
    let SummaryUpdate::Summary(summary) = events.recv_timeout(WAIT).unwrap() else {
        panic!("summary expected")
    };
    assert_eq!(summary.text, "第一场 总结");
    assert!(matches!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Export(_)
    ));
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(false)
    );
    assert_eq!(first.metadata().unwrap().summary_cursor, 1);
    assert!(manager.has_worker());
    assert!(!manager.has_running_worker());
    manager.retire(Some(first)).unwrap();
}

#[test]
fn observer_can_reenter_manager_during_live_and_resumed_updates() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let manager = Arc::new(manager);
    let store = meeting(&root, "重入");
    let (send, events) = mpsc::channel();
    let weak_manager = Arc::downgrade(&manager);
    let weak_store = Arc::downgrade(&store);
    manager
        .ensure_worker(
            store.clone(),
            &MeetingSettings::default(),
            false,
            Arc::new(move |update| {
                weak_manager
                    .upgrade()
                    .unwrap()
                    .resume_updates(&weak_store.upgrade().unwrap());
                let _ = send.send(update);
            }),
        )
        .unwrap();
    manager.request().unwrap();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    entered.recv_timeout(WAIT).unwrap();
    assert!(manager.retire(Some(store.clone())).unwrap());
    manager
        .resume_background(store.directory())
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    wait(|| !manager.has_running_worker());
    assert!(events.try_recv().is_err());
    let resumer = {
        let (manager, store) = (manager.clone(), store.clone());
        thread::spawn(move || manager.resume_updates(&store))
    };
    assert!(matches!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Summary(_)
    ));
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Export(String::new())
    );
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(false)
    );
    resumer.join().unwrap();
    assert!(events.try_recv().is_err());
    manager.retire(Some(store)).unwrap();
}

#[test]
fn resumed_observer_panic_does_not_drop_later_updates() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let store = meeting(&root, "观察者");
    let (observe, events) = observer();
    manager
        .ensure_worker(
            store.clone(),
            &MeetingSettings::default(),
            false,
            Arc::new(move |update| {
                assert!(
                    !matches!(update, SummaryUpdate::Summary(_)),
                    "fixture observer panic"
                );
                observe(update);
            }),
        )
        .unwrap();
    manager.request().unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    assert!(manager.retire(Some(store.clone())).unwrap());
    manager
        .resume_background(store.directory())
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    wait(|| !manager.has_running_worker());
    manager.resume_updates(&store);
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Export(String::new())
    );
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(false)
    );
    assert!(events.try_recv().is_err());
    manager.retire(Some(store)).unwrap();
}

#[test]
fn test_deleting_a_meeting_waits_for_its_summary() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let store = meeting(&root, "第一场");
    manager
        .ensure_worker(
            store.clone(),
            &MeetingSettings::default(),
            false,
            observer().0,
        )
        .unwrap();
    manager.request().unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert!(manager.retire(Some(store.clone())).unwrap());
    assert_eq!(
        manager
            .release_background(store.directory())
            .unwrap_err()
            .message,
        "该会议正在总结，请等总结完成后再删除"
    );
    release.send(()).unwrap();
    wait(|| manager.release_background(store.directory()).is_ok());
    assert!(store.metadata().is_err());
    std::fs::remove_dir_all(store.directory()).unwrap();
}

#[test]
fn test_exit_waits_only_briefly_for_a_blocked_summary_and_second_close_is_immediate() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let store = meeting(&root, "第一场");
    let (on_update, events) = observer();
    let observer_lifetime = Arc::downgrade(&on_update);
    manager
        .ensure_worker(store.clone(), &MeetingSettings::default(), false, on_update)
        .unwrap();
    manager.request().unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    manager.retire(Some(store.clone())).unwrap();
    let start = Instant::now();
    manager.shutdown(Duration::from_millis(100)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
    let start = Instant::now();
    manager.shutdown(Duration::from_millis(100)).unwrap();
    assert!(start.elapsed() < Duration::from_millis(100));
    release.send(()).unwrap();
    // The worker and release thread retain the observer until both have exited.
    wait(|| observer_lifetime.upgrade().is_none());
    let reopened = MeetingStore::open(store.directory()).unwrap();
    assert_eq!(reopened.metadata().unwrap().summary_cursor, 0);
    assert!(reopened.summaries().unwrap().is_empty());
    assert!(reopened.summary_errors().unwrap().is_empty());
    assert!(events.try_recv().is_err());
    reopened.close().unwrap();
}

#[test]
fn manual_stop_does_not_request_tail_and_client_replacement_works() {
    let root = Scratch::new();
    let (manager, entered, _release) = manager();
    let store = meeting(&root, "第一场");
    let settings = MeetingSettings::default();
    manager
        .ensure_worker(store.clone(), &settings, false, observer().0)
        .unwrap();
    manager.configure(Duration::from_secs(60), false);
    manager.close_current(false).unwrap();
    wait(|| !manager.has_running_worker());
    assert!(entered.try_recv().is_err());
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    let (observer, events) = observer();
    manager
        .ensure_worker(store.clone(), &settings, false, observer)
        .unwrap();
    manager.set_client(Arc::new(Fast));
    assert!(manager.request().unwrap());
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    let SummaryUpdate::Summary(summary) = events.recv_timeout(WAIT).unwrap() else {
        panic!("summary expected")
    };
    assert_eq!(summary.model, "replacement");
    assert_eq!(store.metadata().unwrap().summary_cursor, 1);
    manager.retire(Some(store)).unwrap();
    manager.shutdown(WAIT).unwrap();
}

#[test]
fn automatic_schedule_respects_interval_and_manual_mode() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let root = Scratch::new();
    let base = Instant::now();
    let seconds = Arc::new(AtomicU64::new(0));
    let clock = seconds.clone();
    let manager = DesktopSummaryManager::with_clock(
        Arc::new(|_| Ok(Arc::new(Fast))),
        Arc::new(move || base + Duration::from_secs(clock.load(Ordering::SeqCst))),
    );
    let store = meeting(&root, "排期");
    let (observer, events) = observer();
    manager
        .ensure_worker(store.clone(), &MeetingSettings::default(), false, observer)
        .unwrap();
    seconds.store(600, Ordering::SeqCst);
    assert!(events.recv_timeout(Duration::from_millis(250)).is_err());
    manager.configure(Duration::from_secs(60), true);
    seconds.store(659, Ordering::SeqCst);
    assert!(events.recv_timeout(Duration::from_millis(250)).is_err());
    seconds.store(660, Ordering::SeqCst);
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Busy(true)
    );
    assert!(matches!(
        events.recv_timeout(WAIT).unwrap(),
        SummaryUpdate::Summary(_)
    ));
    assert_eq!(store.metadata().unwrap().summary_cursor, 1);
    manager.retire(Some(store)).unwrap();
    manager.shutdown(WAIT).unwrap();
}

#[test]
fn simultaneous_background_workers_share_shutdown_deadline() {
    let root = Scratch::new();
    let (manager, entered, release) = manager();
    let first = meeting(&root, "第一场");
    let second = meeting(&root, "第二场");
    for store in [&first, &second] {
        manager
            .ensure_worker(
                store.clone(),
                &MeetingSettings::default(),
                false,
                observer().0,
            )
            .unwrap();
        assert!(manager.request().unwrap());
        assert_eq!(
            entered.recv_timeout(WAIT).unwrap(),
            store.metadata().unwrap().title
        );
        assert!(manager.retire(Some(store.clone())).unwrap());
    }
    let start = Instant::now();
    manager.shutdown(Duration::from_millis(300)).unwrap();
    assert!(start.elapsed() < Duration::from_millis(550));
    for store in [&first, &second] {
        assert!(store.metadata().is_err());
        let reopened = MeetingStore::open(store.directory()).unwrap();
        assert_eq!(reopened.metadata().unwrap().summary_cursor, 0);
        reopened.close().unwrap();
        release.send(()).unwrap();
    }
}

#[test]
fn summary_manager_uses_shared_prompt_and_codepoint_budget() {
    use lc_meetings::{client::InferenceSettings, prompts::summary_input};
    use serde_json::Value;
    struct InputRecorder(mpsc::Sender<String>);
    impl SummaryClient for InputRecorder {
        fn model(&self) -> &str {
            "fixture"
        }
        fn summarize(
            &self,
            title: &str,
            entries: &[TranscriptEntry],
            previous: &str,
        ) -> lc_meetings::Result<String> {
            self.0
                .send(summary_input(title, entries, previous))
                .unwrap();
            Ok("总结".into())
        }
    }
    let fixture: Value = serde_json::from_str(include_str!(
        "../../lc-meetings/tests/fixtures/step3/summary_prompts.json"
    ))
    .unwrap();
    let case = &fixture["cases"][0];
    let expected_prompt = case["system_prompt"].as_str().unwrap().to_owned();
    let (send, inputs) = mpsc::channel();
    let manager = DesktopSummaryManager::new(Arc::new(move |settings| {
        let InferenceSettings::Http(inference) = settings.summary_settings()? else {
            panic!("HTTP expected")
        };
        assert_eq!(
            inference.system_prompt.as_bytes(),
            expected_prompt.as_bytes()
        );
        assert_eq!(inference.timeout, Duration::from_secs(90));
        Ok(Arc::new(InputRecorder(send.clone())))
    }));
    let root = Scratch::new();
    let store =
        Arc::new(MeetingStore::create(root.path(), case["title"].as_str().unwrap()).unwrap());
    let entries: Vec<TranscriptEntry> = serde_json::from_value(case["entries"].clone()).unwrap();
    for entry in &entries {
        store
            .append(
                &entry.source_key,
                entry.start_seconds,
                entry.end_seconds,
                &entry.text,
            )
            .unwrap();
    }
    let mut settings = MeetingSettings::default();
    settings.api_profiles[0].model = Some("fixture".into());
    settings.api_profiles[0].api_key = Some("sk-test-fake-01".into());
    let (on_update, events) = observer();
    manager
        .ensure_worker(store.clone(), &settings, false, on_update)
        .unwrap();
    manager.request().unwrap();
    assert_eq!(
        inputs.recv_timeout(WAIT).unwrap().as_bytes(),
        case["content"].as_str().unwrap().as_bytes()
    );
    wait(|| !manager.is_pending());
    assert!(
        events
            .try_iter()
            .any(|event| matches!(event, SummaryUpdate::Summary(_)))
    );
    manager.retire(Some(store)).unwrap();

    let budgets: Value = serde_json::from_str(include_str!(
        "../../lc-meetings/tests/fixtures/step3/codepoint_budgets.json"
    ))
    .unwrap();
    for case in budgets["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["id"].as_str().unwrap().starts_with("summary-batch-"))
    {
        let store = Arc::new(MeetingStore::create(root.path(), "预算").unwrap());
        let entries: Vec<TranscriptEntry> =
            serde_json::from_value(case["entries"].clone()).unwrap();
        for entry in &entries {
            store
                .append(
                    &entry.source_key,
                    entry.start_seconds,
                    entry.end_seconds,
                    &entry.text,
                )
                .unwrap();
        }
        let (on_update, events) = observer();
        let manager = DesktopSummaryManager::new(Arc::new(|_| Ok(Arc::new(Fast))));
        manager
            .ensure_worker(store.clone(), &settings, false, on_update)
            .unwrap();
        manager.request().unwrap();
        wait(|| !manager.is_pending());
        if let Some(error) = case["error"].as_str() {
            assert!(
                events
                    .try_iter()
                    .any(|event| event == SummaryUpdate::Error(error.into()))
            );
            assert_eq!(store.metadata().unwrap().summary_cursor, 0);
        } else {
            assert_eq!(
                store.metadata().unwrap().summary_cursor,
                case["through"].as_i64().unwrap()
            );
            assert_eq!(store.summaries().unwrap().len(), 2);
        }
        manager.retire(Some(store)).unwrap();
    }
}
