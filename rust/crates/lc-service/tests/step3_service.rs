mod e1_support;
mod support;

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use lc_meetings::chat::{ChatClient, ChatMessageInput};
use lc_meetings::worker::SummaryClient;
use lc_meetings::{ApiProfile, MeetingError, MeetingStore, TranscriptEntry};
use lc_service::chat::ChatLifecycle;
use lc_service::{
    CaptionSettings, ConfigureChat, DesktopService, DesktopServiceFactories, EventObserver,
    ServiceEvent, ServiceFacade,
};
use lc_translation::Translator;
use parking_lot::Mutex;
use serde_json::{Value, json};

use e1_support::*;
use support::Scratch;

const KEY: &str = "sk-test-fake-01";

fn profile(id: &str, model: &str) -> ApiProfile {
    serde_json::from_value(json!({
        "id": id, "name": id, "model": model, "api_key": KEY,
        "base_url": "http://127.0.0.1:1/v1"
    }))
    .unwrap()
}

fn fixture(
    root: &Scratch,
    factories: DesktopServiceFactories,
) -> (DesktopService, Arc<FakeRuntime>, Receiver<ServiceEvent>) {
    let (send, events) = unbounded();
    let observer: Arc<EventObserver> = Arc::new(move |event| {
        let _ = send.send(event);
    });
    let runtime = Arc::new(FakeRuntime::default());
    let service = DesktopService::builder(options(root.path()))
        .runtime(runtime.clone())
        .http(Arc::new(NoHttp))
        .factories(factories)
        .observer(Some(observer))
        .build()
        .unwrap();
    (service, runtime, events)
}

fn event(events: &Receiver<ServiceEvent>, name: &str) -> ServiceEvent {
    let until = Instant::now() + LIMIT;
    loop {
        let event = events.recv_deadline(until).unwrap();
        if event.name == name {
            return event;
        }
    }
}

struct Summary {
    model: String,
    gate: Arc<Mutex<Option<Gate>>>,
}

impl SummaryClient for Summary {
    fn model(&self) -> &str {
        &self.model
    }

    fn summarize(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        _: &str,
    ) -> lc_meetings::Result<String> {
        let gate = self.gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        if self.model == "failed" {
            return Err(MeetingError::new(
                "summary_error",
                format!("总结失败 {KEY}"),
            ));
        }
        assert!(!entries.is_empty());
        Ok(format!("{title}：总结"))
    }

    fn redact(&self, text: &str) -> String {
        text.replace(KEY, "[redacted]")
    }
}

fn summary_factories(gate: Option<Gate>) -> DesktopServiceFactories {
    let gate = Arc::new(Mutex::new(gate));
    DesktopServiceFactories {
        summary: Some(Arc::new(move |settings| {
            Ok(Arc::new(Summary {
                model: settings.model.clone().unwrap(),
                gate: gate.clone(),
            }))
        })),
        ..DesktopServiceFactories::default()
    }
}

#[test]
fn test_record_summary_export_reopen_and_caption_mode_reuses_runtime() {
    let root = Scratch::new();
    let (service, runtime, events) = fixture(&root, summary_factories(None));
    service
        .set_api_profiles(vec![profile("test", "first")], "test")
        .unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    end(&service, false);
    event(&events, "summary.summary");
    let meeting = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(meeting.metadata.summary_cursor, 1);
    assert_eq!(meeting.summaries.len(), 1);
    assert_eq!(meeting.entries[0].text, TRANSCRIPT);
    let markdown = std::fs::read_to_string(meeting.directory.join("summaries.md")).unwrap();
    assert!(markdown.contains("测试会议：总结"));
    assert!(!markdown.contains(KEY));
    assert!(service.export_meeting().unwrap().success);
    assert_eq!(
        service.open_meeting(&meeting.directory).unwrap().entries,
        meeting.entries
    );

    service.start(request("captions")).unwrap();
    recording(&service);
    end(&service, false);
    assert!(service.snapshot().unwrap().meeting.is_none());
    assert_eq!(service.list_meetings().unwrap().len(), 1);
    assert_eq!(runtime.preparations.load(Ordering::SeqCst), 2);
    assert_eq!(runtime.loads.load(Ordering::SeqCst), 1);
}

#[test]
fn round2_standalone_detaches_without_losing_summary_or_stopping_next_session() {
    let root = Scratch::new();
    let (gate, hold) = Gate::setup();
    let (service, _, events) = fixture(&root, summary_factories(Some(gate)));
    service
        .set_api_profiles(vec![profile("test", "model")], "test")
        .unwrap();
    service.configure_schedule(5, false).unwrap();
    let first = historical_meeting(root.path(), "原会");
    let id = service.open_meeting(&first).unwrap().metadata.id;
    assert!(service.summary_request().unwrap());
    hold.entered();
    let old = service.start(request("captions")).unwrap();
    recording(&service);
    let detached = events.try_iter().any(|e| e.name == "meeting.cleared");
    assert!(service.snapshot().unwrap().meeting.is_none());
    end(&service, false);
    let next = service.start(request("captions")).unwrap();
    recording(&service);
    service.stop_session(&old.session_id, true).unwrap();
    assert_eq!(service.snapshot().unwrap().state, "recording");
    service.stop_session(&next.session_id, false).unwrap();
    end(&service, false);
    let reopened = service.open_meeting(&first).unwrap();
    assert_eq!(reopened.metadata.id, id);
    hold.release();
    event(&events, "summary.summary");
    let saved = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(saved.metadata.id, id);
    assert_eq!(saved.metadata.summary_cursor, 1);
    assert!(detached);
}

#[test]
fn test_manual_summary_and_failure_checkpoint() {
    let root = Scratch::new();
    let (service, _, events) = fixture(&root, summary_factories(None));
    service
        .set_api_profiles(vec![profile("test", "failed")], "test")
        .unwrap();
    service.configure_schedule(5, false).unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    end(&service, false);
    assert!(
        service
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .summaries
            .is_empty()
    );

    assert!(service.summary_request().unwrap());
    assert_eq!(
        event(&events, "summary.error").payload,
        "总结失败 [redacted]"
    );
    let failed = service.snapshot().unwrap();
    assert_eq!(failed.summary_state, "总结失败 [redacted]");
    let meeting = failed.meeting.unwrap();
    assert_eq!(meeting.metadata.summary_cursor, 0);
    assert_eq!(meeting.summary_errors[0].message, "总结失败 [redacted]");
    service
        .set_api_profiles(vec![profile("test", "recovered")], "test")
        .unwrap();
    assert!(service.summary_request().unwrap());
    event(&events, "summary.summary");
    let meeting = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(meeting.metadata.summary_cursor, 1);
    assert_eq!(meeting.summaries[0].model, "recovered");
    until(|| !service.snapshot().unwrap().summary_busy);
}

#[test]
fn test_summary_client_switch_keeps_inflight_snapshot() {
    let root = Scratch::new();
    let (gate, hold) = Gate::setup();
    let (service, _, events) = fixture(&root, summary_factories(Some(gate)));
    service
        .set_api_profiles(vec![profile("test", "old")], "test")
        .unwrap();
    service.configure_schedule(5, false).unwrap();
    let directory = historical_meeting(root.path(), "客户端快照");
    service.open_meeting(&directory).unwrap();
    assert!(service.summary_request().unwrap());
    hold.entered();
    service
        .set_api_profiles(vec![profile("test", "new")], "test")
        .unwrap();
    let store = MeetingStore::open(&directory).unwrap();
    store.append("second", 2.0, 3.0, "新尾段").unwrap();
    hold.release();
    event(&events, "summary.summary");
    assert_eq!(
        service.snapshot().unwrap().meeting.unwrap().summaries[0].model,
        "old"
    );
    until(|| !service.snapshot().unwrap().summary_busy);
    assert!(service.summary_request().unwrap());
    event(&events, "summary.summary");
    let meeting = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(
        meeting
            .summaries
            .iter()
            .map(|s| &*s.model)
            .collect::<Vec<_>>(),
        ["old", "new"]
    );
    assert_eq!(meeting.metadata.summary_cursor, 2);
}

#[test]
fn test_reopened_meeting_snapshot_precedes_its_resumed_summary() {
    let root = Scratch::new();
    let (gate, hold) = Gate::setup();
    let (service, _, events) = fixture(&root, summary_factories(Some(gate)));
    service
        .set_api_profiles(vec![profile("test", "model")], "test")
        .unwrap();
    service.configure_schedule(5, false).unwrap();
    let first = historical_meeting(root.path(), "先总结的会议");
    let first_id = service.open_meeting(&first).unwrap().metadata.id;
    assert!(service.summary_request().unwrap());
    hold.entered();
    event(&events, "summary.busy");

    let next = service.start(request("meeting")).unwrap();
    recording(&service);
    assert_ne!(
        service.snapshot().unwrap().meeting.unwrap().metadata.id,
        first_id
    );
    assert_eq!(
        service.delete_meeting(&first).unwrap_err().message,
        "该会议正在总结，请等总结完成后再删除"
    );
    assert!(first.is_dir());
    end(&service, false);
    for _ in events.try_iter() {}
    let loaded = service.open_meeting(&first).unwrap();
    assert_eq!(loaded.metadata.id, first_id);
    assert_eq!(loaded.metadata.summary_cursor, 0);
    let load = event(&events, "meeting.loaded");
    let busy = event(&events, "summary.busy");
    assert_eq!(busy.payload, true);
    hold.release();
    let finished = event(&events, "summary.summary");
    assert!(load.sequence < busy.sequence && busy.sequence < finished.sequence);
    assert_eq!(
        finished.session_id.as_deref(),
        Some(next.session_id.as_str())
    );
    assert_eq!(
        service
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .metadata
            .summary_cursor,
        1
    );
    service.start(request("captions")).unwrap();
    end(&service, false);
    assert!(!service.delete_meeting(&first).unwrap().current);
    assert!(!first.exists());
}

struct BlockedSummary {
    started: Sender<()>,
    release: Receiver<()>,
    finished: Sender<()>,
}

impl SummaryClient for BlockedSummary {
    fn model(&self) -> &str {
        "blocked"
    }

    fn summarize(&self, _: &str, _: &[TranscriptEntry], _: &str) -> lc_meetings::Result<String> {
        let _ = self.started.send(());
        let _ = self.release.recv_timeout(Duration::from_secs(8));
        let _ = self.finished.send(());
        Ok("已关闭之后的结果".into())
    }
}

#[test]
fn test_exit_waits_only_briefly_for_a_blocked_summary_and_second_close_is_immediate() {
    let root = Scratch::new();
    let (start, started) = bounded(1);
    let (release, waiting) = bounded(1);
    let (finish, finished) = bounded(1);
    let client = Arc::new(BlockedSummary {
        started: start,
        release: waiting,
        finished: finish,
    });
    let (service, _, _) = fixture(
        &root,
        DesktopServiceFactories {
            summary: Some(Arc::new(move |_| Ok(client.clone()))),
            ..DesktopServiceFactories::default()
        },
    );
    let directory = historical_meeting(root.path(), "退出中的会议");
    service.open_meeting(&directory).unwrap();
    assert!(service.summary_request().unwrap());
    started.recv_timeout(LIMIT).unwrap();
    let began = Instant::now();
    service.close().unwrap();
    assert!((Duration::from_millis(2900)..LIMIT).contains(&began.elapsed()));
    let began = Instant::now();
    service.close().unwrap();
    assert!(began.elapsed() < Duration::from_millis(200));
    release.send(()).unwrap();
    finished.recv_timeout(LIMIT).unwrap();
    let store = MeetingStore::open(&directory).unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    assert!(store.summaries().unwrap().is_empty());
}

struct TestTranslator {
    calls: Sender<(String, String, String)>,
    gate: Arc<Mutex<Option<Gate>>>,
}

impl Translator for TestTranslator {
    fn translate(&self, text: &str, source: &str, target: &str) -> Result<String, String> {
        self.calls
            .send((text.into(), source.into(), target.into()))
            .unwrap();
        let gate = self.gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        if target == "ja" {
            return Err(format!("翻译失败 {KEY}"));
        }
        Ok(format!("{target}: {text}"))
    }
}

#[test]
fn test_service_translation_pairing_settings_and_original_preservation() {
    let root = Scratch::new();
    let (sender, calls) = unbounded();
    let (gate, hold) = Gate::setup();
    let gate = Arc::new(Mutex::new(Some(gate)));
    let factories = DesktopServiceFactories {
        translation: Some(Arc::new(move |_| {
            Ok(Arc::new(TestTranslator {
                calls: sender.clone(),
                gate: gate.clone(),
            }))
        })),
        ..DesktopServiceFactories::default()
    };
    let (service, _, events) = fixture(&root, factories);
    service
        .set_api_profiles(vec![profile("test", "translator")], "test")
        .unwrap();
    service.configure_schedule(5, false).unwrap();
    let captions = |target: &str| CaptionSettings {
        target_language: target.into(),
        ..CaptionSettings::default()
    };
    service.configure_captions(captions("en")).unwrap();
    let mut start = file_request(root.path());
    start.selection.language = "zh".into();
    service.start(start).unwrap();
    assert!(service.wait(LIMIT));
    assert!(calls.try_recv().is_err());
    let recorded: Vec<_> = events.try_iter().collect();
    let units = recorded
        .iter()
        .position(|event| event.name == "translation.units")
        .unwrap();
    assert_eq!(recorded[units - 1].name, "captions");
    let snapshot = service.snapshot().unwrap();
    assert_eq!(snapshot.translation_units.len(), 3);
    assert_eq!(snapshot.captions.len(), 3);
    assert!(snapshot.translations.is_empty());

    assert!(service.watch_captions(true).unwrap());
    hold.entered();
    until(|| {
        service
            .snapshot()
            .unwrap()
            .translations
            .iter()
            .any(|item| item.state == "running")
    });
    let tasks = service.snapshot().unwrap().translations;
    assert_eq!(tasks.iter().filter(|r| r.state == "queued").count(), 2);
    assert_eq!(tasks.iter().filter(|r| r.state == "running").count(), 1);
    assert_eq!(
        calls.recv_timeout(LIMIT).unwrap(),
        (TRANSCRIPT.into(), "zh".into(), "en".into())
    );
    assert!(!service.watch_captions(false).unwrap());
    assert!(service.snapshot().unwrap().translations.is_empty());
    assert!(service.configure_captions(captions("invalid")).is_err());
    assert_eq!(
        service.configuration().unwrap().captions.target_language,
        "en"
    );
    service.configure_captions(captions("ja")).unwrap();
    service.watch_captions(true).unwrap();
    hold.release();
    assert_eq!(
        event(&events, "translation").payload["error"],
        "翻译失败 [redacted]"
    );
    let snapshot = service.snapshot().unwrap();
    assert_eq!(snapshot.translation_state, "翻译失败 [redacted]");
    assert!(
        snapshot
            .translations
            .iter()
            .all(|result| result.target_language == "ja")
    );
    assert_eq!(snapshot.meeting.unwrap().entries[0].text, TRANSCRIPT);

    service.configure_captions(captions("en")).unwrap();
    let ready = event(&events, "translation.reset");
    let translated = loop {
        let translation = event(&events, "translation");
        if translation.sequence > ready.sequence && translation.payload["target_language"] == "en" {
            break translation;
        }
    };
    let snapshot = service.snapshot().unwrap();
    assert!(snapshot.translations.iter().any(|result| result.key
        == translated.payload["key"].as_str().unwrap()
        && result.source_text == TRANSCRIPT
        && result.text == format!("en: {TRANSCRIPT}")));
    service
        .configure_captions(CaptionSettings {
            enabled: false,
            ..captions("en")
        })
        .unwrap();
    assert!(service.snapshot().unwrap().translations.is_empty());
    service.close().unwrap();
    let (reopened, _, _) = fixture(&root, DesktopServiceFactories::default());
    let configuration = reopened.configuration().unwrap();
    assert!(!configuration.captions.enabled);
    assert_eq!(configuration.captions.target_language, "en");
}

struct PanickingChatLifecycle;

impl ChatLifecycle for PanickingChatLifecycle {
    fn forget(&self, _: &str, _: &Path) -> lc_service::Result<()> {
        Ok(())
    }

    fn close(&self) -> lc_service::Result<()> {
        panic!("fixture chat lifecycle panic");
    }
}

#[test]
fn shutdown_continues_cleanup_after_chat_lifecycle_panics() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let service = DesktopService::builder(options(root.path()))
        .runtime(runtime.clone())
        .http(Arc::new(NoHttp))
        .chat_lifecycle(Arc::new(PanickingChatLifecycle))
        .build()
        .unwrap();
    service.configure_schedule(5, false).unwrap();
    service.start(file_request(root.path())).unwrap();
    assert!(service.wait(LIMIT));
    assert!(runtime.loaded.load(Ordering::SeqCst));

    let error = service.close().unwrap_err();
    assert_eq!(error.code, "request_failed");
    assert_eq!(error.message, "关闭桌面服务失败");
    assert!(service.snapshot().unwrap().meeting.is_none());
    assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
    assert_eq!(service.close().unwrap_err(), error);
    assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
}

struct PreviewClient {
    gate: Arc<Mutex<Option<Gate>>>,
    citation: usize,
}

impl ChatClient for PreviewClient {
    fn model(&self) -> &str {
        "preview"
    }

    fn chat(&self, _: &[ChatMessageInput]) -> lc_meetings::Result<String> {
        unreachable!("the meeting agent uses the streaming entry point")
    }

    fn stream_chat(
        &self,
        _: &[ChatMessageInput],
        _: &AtomicBool,
        on_delta: Option<&mut dyn FnMut(&str)>,
        _: &str,
    ) -> lc_meetings::Result<String> {
        let on_delta = on_delta.unwrap();
        on_delta(r#"{"text":"周五"#);
        let gate = self.gate.lock().take().unwrap();
        gate.block();
        on_delta("验收。");
        Ok(format!(
            r#"{{"text":"周五验收。","citations":[{}]}}"#,
            self.citation
        ))
    }
}

#[test]
fn test_chat_preview_is_bound_to_the_pending_request() {
    for (outcome, citation) in [("completed", 0), ("cancelled", 0), ("failed", 999)] {
        let root = Scratch::new();
        let (gate, hold) = Gate::setup();
        let gate = Arc::new(Mutex::new(Some(gate)));
        let (service, _, events) = fixture(
            &root,
            DesktopServiceFactories {
                chat: Some(Arc::new(move |_, _| {
                    Ok(Arc::new(PreviewClient {
                        gate: gate.clone(),
                        citation,
                    }))
                })),
                ..DesktopServiceFactories::default()
            },
        );
        service
            .set_api_profiles(vec![profile("test", "preview")], "test")
            .unwrap();
        let store = MeetingStore::create(&root.path().join("data/meetings"), "合成会议").unwrap();
        store.append("sample", 3.0, 8.0, "决定周五验收。").unwrap();
        let directory = store.directory().to_owned();
        store.close().unwrap();
        service.open_meeting(&directory).unwrap();
        let request = service.chat_send(&json!("何时验收？")).unwrap();
        hold.entered();
        let preview = event(&events, "chat.preview");
        assert_eq!(
            preview.payload,
            json!({
                "meeting_id": request["meeting_id"], "request_id": request["request_id"],
                "text": "周五", "revision": 1
            })
        );
        let snapshot = service.chat_list().unwrap();
        assert_eq!(snapshot["preview"], preview.payload);
        assert_eq!(snapshot["messages"][1]["status"], "pending");
        assert_eq!(snapshot["messages"][1]["text"], "");
        assert_eq!(
            service.configuration().unwrap().chat_api_profile.as_deref(),
            Some("test")
        );
        if outcome == "cancelled" {
            let meeting = request["meeting_id"].as_str().unwrap();
            let answer = request["request_id"].as_str().unwrap();
            assert!(!service.chat_cancel_request("another", answer).unwrap());
            assert!(!service.chat_cancel_request(meeting, "old").unwrap());
            assert!(service.chat_cancel_request(meeting, answer).unwrap());
        }
        hold.release();
        let terminal = loop {
            let updated = event(&events, "chat.updated");
            if updated.payload["messages"][1]["status"] != "pending" {
                break updated;
            }
        };
        assert!(terminal.sequence > preview.sequence);
        assert_eq!(terminal.payload.as_object().unwrap().len(), 5);
        assert_eq!(terminal.payload["meeting_id"], request["meeting_id"]);
        let snapshot = service.chat_list().unwrap();
        assert!(snapshot["preview"].is_null());
        assert_eq!(snapshot["messages"][1]["status"], outcome);
        assert_eq!(
            snapshot["messages"][1]["text"],
            if outcome == "completed" {
                "周五验收。\n\n来源：[00:00:03–00:00:08]"
            } else {
                ""
            }
        );
        service.close().unwrap();
    }
}

#[test]
fn test_old_settings_defaults_independence_and_validation() -> io::Result<()> {
    let root = Scratch::new();
    let settings = root.path().join("data/meeting-settings.json");
    std::fs::create_dir_all(settings.parent().unwrap())?;
    std::fs::write(
        &settings,
        r#"{"base_url":"http://127.0.0.1:1/v1","model":"original","api_key":"sk-test-fake-01"}"#,
    )?;
    let before = std::fs::read(&settings)?;
    let (service, _, _) = fixture(&root, DesktopServiceFactories::default());
    assert!(service.chat_usage(&Value::String(String::new())).unwrap()["meeting_id"].is_null());
    assert_eq!(
        service.chat_send(&json!("问题")).unwrap_err().message,
        "请先打开或开始会议"
    );
    assert_eq!(
        service.configuration().unwrap().chat_model.as_deref(),
        Some("")
    );
    for (id, capacity, effort) in [
        ("missing", 8192, "high"),
        ("default", 8191, "high"),
        ("default", 8192, "bad"),
    ] {
        assert!(
            service
                .configure_chat(ConfigureChat {
                    api_profile_id: Some(id.into()),
                    context_tokens: Some(capacity),
                    model: Some("override".into()),
                    reasoning_effort: Some(effort.into()),
                })
                .is_err()
        );
        assert_eq!(std::fs::read(&settings)?, before);
    }
    service
        .configure_chat(ConfigureChat {
            api_profile_id: Some("default".into()),
            context_tokens: Some(8192),
            model: Some(" override ".into()),
            reasoning_effort: Some("high".into()),
        })
        .unwrap();
    service
        .configure_chat(ConfigureChat {
            api_profile_id: None,
            context_tokens: Some(9000),
            model: None,
            reasoning_effort: None,
        })
        .unwrap();
    service.close().unwrap();
    let (other, _, _) = fixture(&root, DesktopServiceFactories::default());
    let configuration = other.configuration().unwrap();
    assert_eq!(configuration.chat_model.as_deref(), Some("override"));
    assert_eq!(configuration.chat_reasoning_effort.as_deref(), Some("high"));
    assert_eq!(configuration.model.as_deref(), Some("original"));
    assert_eq!(
        other.chat_usage(&json!("问答")).unwrap()["context_tokens"],
        9000
    );
    Ok(())
}

struct CapturedChat {
    sent: Sender<Vec<ChatMessageInput>>,
    gate: Arc<Mutex<Option<Gate>>>,
    response: &'static str,
}

impl ChatClient for CapturedChat {
    fn model(&self) -> &str {
        "independent-chat"
    }

    fn chat(&self, messages: &[ChatMessageInput]) -> lc_meetings::Result<String> {
        self.sent.send(messages.to_vec()).unwrap();
        let gate = self.gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        Ok(self.response.into())
    }
}

fn captured_chat(
    gate: Option<Gate>,
    response: &'static str,
) -> (
    DesktopServiceFactories,
    Receiver<Vec<ChatMessageInput>>,
    Receiver<lc_meetings::client::SummarySettings>,
) {
    use lc_meetings::client::InferenceSettings;

    let (sent, messages) = unbounded();
    let (chosen, settings) = unbounded();
    let gate = Arc::new(Mutex::new(gate));
    let factory = move |configuration: &lc_service::MeetingSettings,
                        prompt: &str|
          -> lc_service::Result<Arc<dyn ChatClient>> {
        let (_, InferenceSettings::Http(inference)) = configuration.chat_settings(prompt)? else {
            unreachable!("fixture uses HTTP settings");
        };
        chosen.send(inference).unwrap();
        Ok(Arc::new(CapturedChat {
            sent: sent.clone(),
            gate: gate.clone(),
            response,
        }))
    };
    (
        DesktopServiceFactories {
            chat: Some(Arc::new(factory)),
            ..DesktopServiceFactories::default()
        },
        messages,
        settings,
    )
}

#[test]
fn test_chat_rename_while_recording_and_meeting_switch() {
    let root = Scratch::new();
    let (gate, hold) = Gate::setup();
    let (factories, messages, settings) =
        captured_chat(Some(gate), r#"{"text":"周五交付。","citations":[0]}"#);
    let (service, _, events) = fixture(&root, factories);
    service.configure_schedule(5, false).unwrap();
    service
        .set_api_profiles(
            vec![profile("summary", "summary"), profile("chat", "chat")],
            "summary",
        )
        .unwrap();
    service
        .configure_chat(ConfigureChat {
            api_profile_id: Some("chat".into()),
            context_tokens: Some(999_000),
            model: Some("override".into()),
            reasoning_effort: Some("high".into()),
        })
        .unwrap();
    let session = service.start(request("meeting")).unwrap();
    recording(&service);
    let renamed = service.rename_meeting("新名").unwrap();
    let snapshot = service.snapshot().unwrap();
    assert!(snapshot.active);
    let directory = snapshot.meeting.unwrap().directory;
    assert_eq!(service.list_meetings().unwrap()[0].title, "新名");
    let store = MeetingStore::open(&directory).unwrap();
    store.append("confirmed", 0.0, 1.0, "周五交付").unwrap();
    store.close().unwrap();

    let empty = service.chat_usage(&json!("")).unwrap();
    let question = json!("何时完成？");
    let usage = service.chat_usage(&question).unwrap();
    assert!(usage["estimated_tokens"].as_u64() > empty["estimated_tokens"].as_u64());
    assert_eq!(usage["retrieval_mode"], false);
    let request = service.chat_send(&question).unwrap();
    assert_eq!(request["estimated_tokens"], usage["estimated_tokens"]);
    hold.entered();
    assert!(!service.chat_cancel_request(&renamed.id, "stale").unwrap());
    assert_eq!(
        service.chat_usage(&json!("")).unwrap()["question_tokens"],
        usage["question_tokens"]
    );
    let inference = settings.recv_timeout(LIMIT).unwrap();
    assert_eq!(inference.model, "override");
    assert_eq!(inference.reasoning_effort, "high");
    assert_eq!(
        inference.system_prompt,
        lc_meetings::meeting_agent::AGENT_PROMPT
    );
    assert!(
        messages
            .recv_timeout(LIMIT)
            .unwrap()
            .iter()
            .any(|m| m.content.contains("周五交付"))
    );

    service
        .configure_chat(ConfigureChat {
            api_profile_id: Some("summary".into()),
            context_tokens: Some(8192),
            model: None,
            reasoning_effort: None,
        })
        .unwrap();
    let configuration = service.configuration().unwrap();
    assert_eq!(configuration.chat_model.as_deref(), Some(""));
    assert_eq!(configuration.model.as_deref(), Some("summary"));
    assert_eq!(
        service.chat_usage(&question).unwrap()["context_tokens"],
        8192
    );
    end(&service, false);

    let other = historical_meeting(root.path(), "另一场会议");
    let other = service.open_meeting(&other).unwrap();
    hold.release();
    let finished = loop {
        let event = event(&events, "chat.updated");
        if event.payload["messages"][1]["status"] == "completed" {
            break event;
        }
    };
    assert_eq!(finished.payload["meeting_id"], renamed.id);
    assert_eq!(
        finished.session_id.as_deref(),
        Some(session.session_id.as_str())
    );
    assert_eq!(
        service.chat_list().unwrap()["meeting_id"],
        other.metadata.id
    );
    assert_eq!(service.chat_list().unwrap()["messages"], json!([]));
    let reopened = service.open_meeting(&directory).unwrap();
    assert_eq!(reopened.metadata.summary_cursor, 0);
    assert_eq!(reopened.metadata.title, "新名");
    assert!(
        service.chat_list().unwrap()["messages"][1]["text"]
            .as_str()
            .unwrap()
            .starts_with("周五交付。")
    );
}

#[test]
fn test_compaction_uses_chat_snapshot_while_recording_and_summary_are_independent() {
    use lc_meetings::chat::ChatHistory;
    use lc_meetings::chat_context::COMPACTION_PROMPT;

    let root = Scratch::new();
    let (gate, hold) = Gate::setup();
    let (factories, messages, settings) = captured_chat(Some(gate), "对话摘要");
    let (service, _, events) = fixture(&root, factories);
    service.configure_schedule(5, false).unwrap();
    let mut chat = profile("chat", "chat");
    chat.protocol = Some("responses".into());
    service
        .set_api_profiles(vec![profile("summary", "summary"), chat], "summary")
        .unwrap();
    service
        .configure_chat(ConfigureChat {
            api_profile_id: Some("chat".into()),
            context_tokens: None,
            model: Some("chat-override".into()),
            reasoning_effort: Some("high".into()),
        })
        .unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    let meeting = service.snapshot().unwrap().meeting.unwrap();
    let history = ChatHistory::open(&meeting.directory).unwrap();
    for i in 0..5 {
        let request = format!("seed-{i}");
        history
            .begin(&request, &"历史问题".repeat(100), "old", 0)
            .unwrap();
        history
            .finish(&request, "completed", &"历史回答".repeat(100), "")
            .unwrap();
    }
    let originals = history.messages().unwrap();
    history.close().unwrap();

    let id = json!(meeting.metadata.id);
    service.chat_compress(&id).unwrap();
    hold.entered();
    assert_eq!(
        service.chat_context_reset(&id).unwrap_err().message,
        "请先等待当前问答或压缩完成"
    );
    let inference = settings.recv_timeout(LIMIT).unwrap();
    assert_eq!(inference.model, "chat-override");
    assert_eq!(inference.reasoning_effort, "high");
    assert_eq!(inference.system_prompt, COMPACTION_PROMPT);
    let request = messages.recv_timeout(LIMIT).unwrap();
    assert!(request[0].content.contains("older_chat_messages"));
    assert!(!request[0].content.contains(TRANSCRIPT));
    service
        .configure_chat(ConfigureChat {
            api_profile_id: None,
            context_tokens: None,
            model: Some("next-model".into()),
            reasoning_effort: None,
        })
        .unwrap();
    end(&service, false);
    let saved = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(saved.metadata.summary_cursor, 0);
    assert_eq!(saved.entries[0].text, TRANSCRIPT);
    assert_eq!(
        service.configuration().unwrap().model.as_deref(),
        Some("summary")
    );
    hold.release();
    let result = loop {
        let event = event(&events, "chat.updated");
        if event.payload["context"]["status"] == "completed" {
            break event;
        }
    };
    assert_eq!(result.payload["context"]["summary"], "对话摘要");
    assert_eq!(result.payload["context"]["through_message"], 6);
    assert_eq!(result.payload["context"]["model"], "independent-chat");
    assert_eq!(service.chat_list().unwrap()["messages"], json!(originals));
}

#[test]
fn test_chat_can_override_an_empty_profile_model_without_changing_summary() {
    use lc_service::MeetingSettings;

    let root = Scratch::new();
    MeetingSettings {
        api_profiles: vec![profile("empty", "")],
        selected_api_profile: "empty".into(),
        ..MeetingSettings::default()
    }
    .save(&root.path().join("data/meeting-settings.json"))
    .unwrap();
    let (factories, messages, settings) =
        captured_chat(None, r#"{"text":"可继续问答。","citations":[0]}"#);
    let (service, _, events) = fixture(&root, factories);
    service
        .configure_chat(ConfigureChat {
            api_profile_id: None,
            context_tokens: None,
            model: Some("chat-only".into()),
            reasoning_effort: None,
        })
        .unwrap();
    let directory = historical_meeting(root.path(), "共用 API");
    service.open_meeting(&directory).unwrap();
    let request = service.chat_send(&json!("问题")).unwrap();
    let input = messages.recv_timeout(LIMIT).unwrap();
    assert!(input.iter().any(|m| m.content.contains("问题")));
    assert!(input.iter().any(|m| m.content.contains("原文")));
    loop {
        let update = event(&events, "chat.updated");
        let answer = &update.payload["messages"][1];
        if answer["status"] == "pending" {
            continue;
        }
        assert_eq!(answer["request_id"], request["request_id"]);
        assert_eq!(answer["status"], "completed");
        assert_eq!(answer["text"], "可继续问答。\n\n来源：[00:00:00–00:00:02]");
        break;
    }
    assert_eq!(settings.recv_timeout(LIMIT).unwrap().model, "chat-only");
    assert_eq!(service.configuration().unwrap().model.as_deref(), Some(""));
    assert_eq!(
        service.summary_request().unwrap_err().message,
        "总结模型、密钥和超时时间需要有效配置"
    );
}

#[test]
fn round7_translation_retire_and_profile_switch_fence_late_responses() {
    let root = Scratch::new();
    let (sent, calls) = unbounded();
    let (gate, hold) = Gate::setup();
    let gate = Arc::new(Mutex::new(Some(gate)));
    let factories = DesktopServiceFactories {
        translation: Some(Arc::new(move |_| {
            Ok(Arc::new(TestTranslator {
                calls: sent.clone(),
                gate: gate.clone(),
            }))
        })),
        ..Default::default()
    };
    let (desktop, _, events) = fixture(&root, factories);
    desktop.configure_schedule(5, false).unwrap();
    desktop
        .set_api_profiles(vec![profile("same", "first")], "same")
        .unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    desktop.watch_captions(true).unwrap();
    hold.entered();
    let old = desktop.snapshot().unwrap().translations[0].generation;
    desktop
        .set_api_profiles(vec![profile("same", "replacement")], "same")
        .unwrap();
    let replacement = desktop.snapshot().unwrap();
    assert_eq!(replacement.translations.len(), 3);
    assert!(
        replacement
            .translations
            .iter()
            .all(|item| item.generation > old && item.state == "queued")
    );
    let other = historical_meeting(root.path(), "另一场会议");
    desktop.open_meeting(&other).unwrap();
    let snapshot = desktop.snapshot().unwrap();
    assert!(
        snapshot.captions.is_empty()
            && snapshot.translation_units.is_empty()
            && snapshot.translations.is_empty()
    );
    hold.release();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    until(|| {
        desktop
            .snapshot()
            .unwrap()
            .translations
            .iter()
            .filter(|item| item.state == "ready")
            .count()
            == 3
    });
    assert!(
        events
            .try_iter()
            .filter(|event| event.name == "translation")
            .all(|event| event.payload["generation"].as_i64().unwrap() > old)
    );
    assert!(calls.try_iter().count() >= 2);
    desktop.close().unwrap();
}

#[test]
fn round7_translation_retries_errors_on_resave_without_resending_ready_units() {
    struct Recovering(Arc<AtomicBool>, Sender<()>);
    impl Translator for Recovering {
        fn translate(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
            self.1.send(()).unwrap();
            if self.0.load(Ordering::SeqCst) {
                Ok("已恢复".into())
            } else {
                Err("翻译服务连接失败".into())
            }
        }
    }
    let root = Scratch::new();
    let available = Arc::new(AtomicBool::new(false));
    let flag = available.clone();
    let (sent, calls) = unbounded();
    let (desktop, _, events) = fixture(
        &root,
        DesktopServiceFactories {
            translation: Some(Arc::new(move |_| {
                Ok(Arc::new(Recovering(flag.clone(), sent.clone())))
            })),
            ..Default::default()
        },
    );
    desktop.configure_schedule(5, false).unwrap();
    desktop
        .set_api_profiles(vec![profile("same", "fixture")], "same")
        .unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    desktop.watch_captions(true).unwrap();
    let settled = |state: &str| {
        let results = desktop.snapshot().unwrap().translations;
        results.len() == 3 && results.iter().all(|item| item.state == state)
    };
    until(|| settled("error"));
    assert_eq!(calls.try_iter().count(), 3);
    assert_eq!(
        desktop.snapshot().unwrap().translation_state,
        "翻译服务连接失败"
    );
    let phases = events
        .try_iter()
        .filter(|e| e.name == "translation.progress" || e.name == "translation")
        .map(|e| e.payload["state"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        phases,
        [
            "queued", "queued", "queued", "running", "error", "running", "error", "running",
            "error"
        ]
    );
    available.store(true, Ordering::SeqCst);
    desktop
        .configure_captions(CaptionSettings::default())
        .unwrap();
    until(|| settled("ready"));
    assert!(desktop.snapshot().unwrap().translation_state.is_empty());
    assert_eq!(calls.try_iter().count(), 1); // Three identical confirmed strings.
    desktop
        .configure_captions(CaptionSettings::default())
        .unwrap();
    assert!(settled("ready"));
    assert!(calls.try_recv().is_err());
    desktop.close().unwrap();
}

#[test]
fn round7_translation_adapter_handles_offline_endpoint_and_retry_to_chinese() {
    use lc_meetings::http_transport::{
        HttpCancellation, HttpCancellationScope, HttpClient, HttpExchange, HttpRequest,
        HttpResponse,
    };
    use lc_service::translation::ApiTranslator;
    struct Offline(AtomicBool);
    struct Reply(&'static str);
    impl HttpClient for Offline {
        fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope> {
            Arc::new(Scope::default())
        }
        fn prepare(&self, request: HttpRequest) -> lc_meetings::Result<Box<dyn HttpExchange>> {
            if !self.0.swap(true, Ordering::SeqCst) {
                return Err(MeetingError::new("http_connection_failed", "offline"));
            }
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let prompt: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(prompt["target_language"], "简体中文");
            let result = match (prompt["source_language"].as_str(), prompt["text"].as_str()) {
                (Some("ja"), Some("おはよう")) => "早上好",
                (Some("en"), Some("Thank you")) => "谢谢",
                _ => panic!("unexpected translation input"),
            };
            Ok(Box::new(Reply(result)))
        }
    }
    impl HttpExchange for Reply {
        fn cancellation(&self) -> Arc<dyn HttpCancellation> {
            Arc::new(Scope::default())
        }
        fn send(self: Box<Self>) -> lc_meetings::Result<HttpResponse> {
            let body = json!({"choices":[{"finish_reason":"stop","message":{"content":self.0}}]});
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: Box::new(io::Cursor::new(body.to_string().into_bytes())),
            })
        }
    }
    let translator = ApiTranslator::new(
        &profile("test", "fake"),
        Arc::new(Offline(AtomicBool::new(false))),
    )
    .unwrap();
    assert!(
        translator
            .translate("おはよう", "ja", "zh")
            .unwrap_err()
            .contains("翻译服务连接失败")
    );
    assert_eq!(
        translator.translate("おはよう", "ja", "zh").unwrap(),
        "早上好"
    );
    assert_eq!(
        translator.translate("Thank you", "en", "zh").unwrap(),
        "谢谢"
    );
}
