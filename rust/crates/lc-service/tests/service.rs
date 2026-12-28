mod e1_support;
#[cfg(windows)]
#[path = "../../lc-meetings/tests/support/fake_agent.rs"]
mod fake_agent;
mod support;

use std::fs;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Sender, bounded, unbounded};
use e1_support::*;
use lc_meetings::TranscriptEntry;
use lc_meetings::chat::{ChatClient, ChatMessageInput};
use lc_meetings::http_transport::{
    HttpCancellation, HttpCancellationScope, HttpClient, HttpExchange, HttpRequest, HttpResponse,
};
use lc_meetings::worker::SummaryClient;
use lc_service::{
    CaptionSettings, ConfigureChat, DesktopService, DesktopServiceFactories, QueryApiModels,
    ServiceFacade,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use support::Scratch;

#[test]
fn test_no_credentials_still_records_and_single_session_drains() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, events) = service(root.path(), runtime);
    let id = service.start(request("meeting")).unwrap().session_id;
    assert_eq!(id.len(), 32);
    recording(&service);
    assert_eq!(
        service.start(request("captions")).unwrap_err().message,
        "请先结束当前任务"
    );
    end(&service, false);
    let meeting = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(meeting.entries[0].text, TRANSCRIPT);
    assert_eq!(meeting.entries[0].source_key, "live:0");
    assert_eq!(meeting.metadata.status, "ended");
    assert_eq!(meeting.metadata.summary_cursor, 0);
    let errors = after_join(&events, "summary.error");
    assert_eq!(errors.len(), 2);
    assert!(
        errors
            .iter()
            .all(|event| event.payload == "总结模型、密钥和超时时间需要有效配置")
    );
}

#[test]
fn test_record_summary_export_reopen_and_caption_mode_reuses_runtime() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, _) = service(root.path(), runtime.clone());
    service.configure_schedule(5, false).unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    end(&service, false);
    let current = service.snapshot().unwrap().meeting.unwrap();
    assert!(
        service
            .meeting_content("transcript")
            .unwrap()
            .text
            .contains(TRANSCRIPT)
    );
    assert!(current.summaries.is_empty());
    service.rename_meeting("新名称").unwrap();
    assert!(service.export_meeting().unwrap().success);
    let opened = service.open_meeting(&current.directory).unwrap();
    assert_eq!(opened.entries, current.entries);
    assert_eq!(opened.metadata.title, "新名称");
    service.start(request("captions")).unwrap();
    recording(&service);
    end(&service, false);
    assert!(service.snapshot().unwrap().meeting.is_none());
    assert_eq!(service.list_meetings().unwrap().len(), 1);
    assert_eq!(runtime.loads.load(SeqCst), 1);
    assert_eq!(runtime.preparations.load(SeqCst), 2);
}

#[test]
fn export_retry_uses_committed_transcript_and_preserves_summary_cursor() {
    let root = Scratch::new();
    let (service, events) = service(root.path(), Arc::new(FakeRuntime::default()));
    service.configure_schedule(5, false).unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    let directory = service.snapshot().unwrap().meeting.unwrap().directory;
    fs::create_dir(directory.join("summaries.md.tmp")).unwrap();
    end(&service, false);
    let meeting = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(meeting.entries[0].text, TRANSCRIPT);
    assert_eq!(meeting.metadata.summary_cursor, 0);
    assert_eq!(meeting.export_error, lc_meetings::store::EXPORT_ERROR);
    assert_eq!(
        after_join(&events, "summary.export")
            .last()
            .unwrap()
            .payload,
        meeting.export_error
    );
    fs::remove_dir(directory.join("summaries.md.tmp")).unwrap();
    assert!(service.export_meeting().unwrap().success);
    assert!(
        fs::read_to_string(directory.join("transcript.md"))
            .unwrap()
            .contains(TRANSCRIPT)
    );
    assert_eq!(
        service
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .metadata
            .summary_cursor,
        0
    );
}

#[test]
fn test_legacy_configuration_roundtrip_and_atomic_profile_selection() {
    let root = Scratch::new();
    fs::create_dir(root.path().join("data")).unwrap();
    let path = root.path().join("data/meeting-settings.json");
    fs::write(
        &path,
        json!({
            "base_url": "http://127.0.0.1/v1", "model": "old",
            "api_key": "fixture-initial-key", "summary_prompt": "自定义"
        })
        .to_string(),
    )
    .unwrap();
    let (desktop, events) = service(root.path(), Arc::new(FakeRuntime::default()));
    let before = desktop.configuration().unwrap();
    assert_eq!(before.summary_prompt, "自定义");
    let mut profile = before.api_profiles[0].clone();
    profile.id = "next".into();
    profile.model = Some(String::new());
    let contents = fs::read(&path).unwrap();
    assert!(
        desktop
            .set_api_profiles(vec![profile.clone()], "next")
            .is_err()
    );
    assert_eq!(
        desktop.configuration().unwrap().selected_api_profile,
        before.selected_api_profile
    );
    assert_eq!(fs::read(&path).unwrap(), contents);
    assert!(events.is_empty());
    profile.model = Some("new-model".into());
    desktop.set_api_profiles(vec![profile], "next").unwrap();
    desktop.set_appearance("dark").unwrap();
    desktop.close().unwrap();
    let (other, _) = service(root.path(), Arc::new(FakeRuntime::default()));
    let config = other.configuration().unwrap();
    assert_eq!(config.appearance, "dark");
    assert_eq!(config.selected_api_profile, "next");
    assert_eq!(config.model.as_deref(), Some("new-model"));
    assert_eq!(config.summary_prompt, "自定义");
}

#[test]
fn nullable_agent_profile_is_projected_in_configuration_event_and_readback() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Arc::new(FakeRuntime::default()));
    let profile = serde_json::from_value(json!({
        "id": "agent", "name": "本地 Agent", "connection": "codex",
        "base_url": null, "api_key": null, "protocol": null,
    }))
    .unwrap();
    desktop.set_api_profiles(vec![profile], "agent").unwrap();
    let configuration = serde_json::to_value(desktop.configuration().unwrap()).unwrap();
    let events = after_join(&events, "configuration");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload, configuration);
    for key in ["base_url", "api_key", "protocol"] {
        assert_eq!(configuration.get(key), Some(&Value::Null));
        assert_eq!(
            configuration["api_profiles"][0].get(key),
            Some(&Value::Null)
        );
    }
}

#[test]
fn test_stop_during_prepare_never_opens_capture() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (gate, control) = Gate::setup();
    *runtime.prepare_gate.lock() = Some(gate);
    let (service, events) = service(root.path(), runtime.clone());
    service.start(request("captions")).unwrap();
    control.entered();
    service.stop(false).unwrap();
    assert_eq!(service.snapshot().unwrap().state, "draining");
    control.release();
    assert!(service.wait(LIMIT));
    assert_eq!(service.snapshot().unwrap().state, "ended");
    assert_eq!(runtime.captures.load(SeqCst), 0);
    assert!(
        after_join(&events, "state")
            .iter()
            .all(|e| e.payload["state"] != "recording")
    );
}

#[test]
fn test_invalid_selection() {
    let root = Scratch::new();
    let (service, events) = service(root.path(), Arc::new(FakeRuntime::default()));
    let mut start = request("meeting");
    start.selection.source = "invalid".into();
    assert_eq!(service.start(start).unwrap_err().message, "不支持的音源");
    let mut start = request("meeting");
    start.selection.language = "invalid".into();
    assert_eq!(service.start(start).unwrap_err().message, "不支持的语言");
    assert!(events.is_empty());
}

#[test]
fn test_event_sequence_and_close_drain() {
    let root = Scratch::new();
    let (service, events) = service(root.path(), Arc::new(FakeRuntime::default()));
    let id = service.start(request("captions")).unwrap().session_id;
    recording(&service);
    service.close().unwrap();
    service.close().unwrap();
    let snapshot = service.snapshot().unwrap();
    assert!(!snapshot.active);
    assert_eq!(snapshot.captions[0].text, TRANSCRIPT);
    let events: Vec<_> = events.try_iter().collect();
    assert!(events.iter().enumerate().all(
        |(i, event)| event.sequence == i as i64 + 1 && event.session_id.as_deref() == Some(&id)
    ));
    assert_eq!(events.last().unwrap().name, "finished");
    assert_eq!(snapshot.sequence as usize, events.len());
}

#[test]
fn test_file_chunks_project_semantic_captions_and_reuse_model() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, events) = service(root.path(), runtime.clone());
    service.configure_schedule(5, false).unwrap();
    let setup: Vec<_> = events.try_iter().collect();
    assert_eq!(
        setup
            .iter()
            .map(|event| event.name.as_str())
            .collect::<Vec<_>>(),
        ["configuration", "translation.reset", "translation.status"]
    );
    assert_eq!(setup[1].payload, Value::Null);
    assert_eq!(setup[2].payload, "请在 API 配置中设置翻译模型和密钥");
    for _ in 0..2 {
        service.start(file_request(root.path())).unwrap();
        assert!(service.wait(LIMIT));
        let snapshot = service.snapshot().unwrap();
        assert_eq!(snapshot.state, "ended");
        let meeting = snapshot.meeting.unwrap();
        assert_eq!(meeting.entries.len(), 3);
        assert_eq!(meeting.entries[0].source_key, "file:1");
        assert_eq!(snapshot.captions.len(), 3);
        assert!(snapshot.pending.is_none());
        let events: Vec<_> = events.try_iter().collect();
        let projected: Vec<_> = events
            .iter()
            .map(|event| event.name.as_str())
            .filter(|name| {
                matches!(
                    *name,
                    "transcript" | "captions.reset" | "captions" | "file.progress"
                ) || name.starts_with("translation.")
            })
            .collect();
        let batch = [
            "transcript",
            "captions",
            "translation.units",
            "file.progress",
        ];
        assert_eq!(
            projected,
            [
                &["captions.reset", "translation.status", "captions"],
                batch.as_slice(),
                &batch,
                &batch,
                &["captions", "translation.units"]
            ]
            .concat()
        );
        for (index, progress) in events
            .iter()
            .enumerate()
            .filter(|(_, event)| event.name == "file.progress")
        {
            assert_eq!(events[index - 3].name, "transcript");
            assert_eq!(events[index - 2].name, "captions");
            assert_eq!(events[index - 1].name, "translation.units");
            assert!(
                progress.payload["processed_seconds"]
                    .as_number()
                    .unwrap()
                    .is_f64()
            );
            assert!(
                progress.payload["chunks_completed"]
                    .as_number()
                    .unwrap()
                    .is_u64()
            );
        }
    }
    assert_eq!(runtime.loads.load(SeqCst), 1);
    assert_eq!(runtime.captures.load(SeqCst), 0);
    assert_eq!(service.list_meetings().unwrap().len(), 2);
}

#[test]
fn test_templates_cancel_isolation_restore_defaults_and_validation() {
    let root = Scratch::new();
    let (service, _) = service(root.path(), Arc::new(FakeRuntime::default()));
    let mut defaults = service.default_templates().unwrap();
    assert_eq!(
        defaults
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["general", "meeting", "learning", "brief"]
    );
    defaults[0].prompt = "新的中文提示词".into();
    assert_ne!(
        service.configuration().unwrap().summary_prompt,
        defaults[0].prompt
    );
    service.set_templates(defaults, "general").unwrap();
    assert_eq!(
        service.configuration().unwrap().summary_prompt,
        "新的中文提示词"
    );
    assert!(service.set_templates(vec![], "").is_err());
    assert_ne!(
        service.default_templates().unwrap()[0].prompt,
        "新的中文提示词"
    );
}

#[test]
fn test_tray_preference_preserves_theme_and_never_stops_recording() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Arc::new(FakeRuntime::default()));
    desktop.set_appearance("dark").unwrap();
    desktop.start(request("captions")).unwrap();
    recording(&desktop);
    desktop.configure_window(true).unwrap();
    assert_eq!(desktop.snapshot().unwrap().state, "recording");
    let config = after_join(&events, "configuration").pop().unwrap().payload;
    assert_eq!(config["appearance"], "dark");
    assert_eq!(config["close_to_tray"], true);
    desktop.set_appearance("light").unwrap();
    assert!(desktop.configuration().unwrap().close_to_tray);
    assert_eq!(desktop.snapshot().unwrap().state, "recording");
    end(&desktop, false);
    desktop.close().unwrap();
    let (reopened, _) = service(root.path(), Arc::new(FakeRuntime::default()));
    assert!(reopened.configuration().unwrap().close_to_tray);
    assert_eq!(reopened.configuration().unwrap().appearance, "light");
    reopened.configure_window(false).unwrap();
    reopened.close().unwrap();
    let (reopened, _) = service(root.path(), Arc::new(FakeRuntime::default()));
    let configuration = reopened.configuration().unwrap();
    assert!(!configuration.close_to_tray);
    assert_eq!(configuration.appearance, "light");
}

struct PreflightClient;

impl ChatClient for PreflightClient {
    fn model(&self) -> &str {
        "override"
    }

    fn chat(&self, _: &[ChatMessageInput]) -> lc_meetings::Result<String> {
        Ok(r#"{"text":"会议原文答复","citations":[0]}"#.into())
    }
}

impl SummaryClient for PreflightClient {
    fn model(&self) -> &str {
        "fixture-model"
    }

    fn summarize(&self, _: &str, _: &[TranscriptEntry], _: &str) -> lc_meetings::Result<String> {
        Ok("会议摘要".into())
    }
}

#[test]
fn reserved_methods_preflight_current_meeting_and_configuration() {
    const KEY: &str = "sk-test-fake-01";
    let root = Scratch::new();
    let (sender, events) = unbounded();
    let service = DesktopService::builder(options(root.path()))
        .observer(Some(Arc::new(move |event| {
            let _ = sender.send(event);
        })))
        .runtime(Arc::new(FakeRuntime::default()))
        .http(Arc::new(NoHttp))
        .factories(DesktopServiceFactories {
            chat: Some(Arc::new(|settings, prompt| {
                settings.chat_settings(prompt)?;
                Ok(Arc::new(PreflightClient))
            })),
            summary: Some(Arc::new(|settings| {
                settings.summary_settings()?;
                Ok(Arc::new(PreflightClient))
            })),
            ..DesktopServiceFactories::default()
        })
        .build()
        .unwrap();
    assert_eq!(
        service.chat_list().unwrap(),
        json!({"meeting_id": null, "messages": []})
    );
    assert!(!service.summary_request().unwrap());
    assert!(!service.chat_cancel(&Value::Null).unwrap());
    assert_eq!(
        service.chat_send(&json!("")).unwrap_err().message,
        "请先打开或开始会议"
    );
    let usage = service.chat_usage(&json!("")).unwrap();
    assert_eq!(usage["meeting_id"], Value::Null);
    assert_eq!(usage["source_tokens"], 0);
    assert_eq!(usage["retrieval_mode"], true);
    assert_eq!(usage["question_tokens"], 0);
    assert_eq!(usage["over_budget"], false);
    assert_eq!(
        service
            .note_call("update", &Default::default())
            .unwrap_err()
            .message,
        "NotesService.update() missing 3 required positional arguments: 'note_id', 'title', and 'content'"
    );
    let arguments = json!({"group_id":"any","unexpected":true});
    assert_eq!(
        service
            .note_call("create", arguments.as_object().unwrap())
            .unwrap_err()
            .message,
        "NotesService.create() got an unexpected keyword argument 'unexpected'"
    );
    let notes_path = root.path().join("data/notes.sqlite3");
    assert!(!notes_path.exists());
    assert_eq!(
        service.note_call("groups", &Default::default()).unwrap(),
        json!([])
    );
    assert!(notes_path.is_file());
    #[cfg(windows)]
    assert_eq!(
        service
            .agent_version(&json!("codex"), &json!(fake_agent::fake_agent()))
            .unwrap(),
        "0.1.0"
    );
    assert_eq!(
        service
            .agent_catalog(&json!("agy"), &json!("bogus.exe"), &json!(false))
            .unwrap_err()
            .message,
        "请选择有效的 agy.exe 完整路径"
    );
    let path = historical_meeting(root.path(), "预检");
    let meeting = service.open_meeting(&path).unwrap();
    assert_eq!(
        service.chat_compress(&Value::Null).unwrap_err().message,
        "当前会议已切换，请重新打开上下文设置"
    );
    let context = service
        .chat_context_reset(&json!(meeting.metadata.id))
        .unwrap();
    assert_eq!(
        context,
        json!({
            "summary": "", "through_message": 0, "model": "", "updated_at": "",
            "status": "idle", "request_id": "", "error": "", "revision": 1
        })
    );
    assert_eq!(
        service.summary_request().unwrap_err().message,
        "总结模型、密钥和超时时间需要有效配置"
    );
    let mut profile = service.configuration().unwrap().api_profiles.remove(0);
    profile.model = Some("fixture-model".into());
    profile.api_key = Some(KEY.into());
    let id = profile.id.clone();
    service.set_api_profiles(vec![profile], &id).unwrap();
    service
        .configure_chat(ConfigureChat {
            api_profile_id: None,
            context_tokens: Some(8192),
            model: Some(" override ".into()),
            reasoning_effort: Some("high".into()),
        })
        .unwrap();
    assert_eq!(
        service.configuration().unwrap().chat_model.as_deref(),
        Some("override")
    );
    let answer = service.chat_send(&json!("question")).unwrap();
    assert_eq!(answer["meeting_id"], meeting.metadata.id);
    let request_id = answer["request_id"].as_str().unwrap();
    assert_eq!(request_id.len(), 32);
    assert!(answer["estimated_tokens"].as_u64().unwrap() > 0);
    assert_eq!(service.configuration().unwrap().chat_api_profile, Some(id));
    until(|| service.chat_list().unwrap()["messages"][1]["status"] != "pending");
    let chat = service.chat_list().unwrap();
    assert_eq!(chat["messages"][1]["request_id"], request_id);
    assert_eq!(chat["messages"][1]["status"], "completed");
    assert_eq!(
        chat["messages"][1]["text"],
        "会议原文答复\n\n来源：[00:00:00–00:00:02]"
    );
    assert!(!chat.to_string().contains(KEY));
    let compression = service
        .chat_compress(&json!(meeting.metadata.id))
        .unwrap_err();
    assert_eq!(compression.code, "request_failed");
    assert_eq!(
        compression.message,
        "没有可压缩的早期对话；最近两轮问答会完整保留"
    );
    assert!(service.summary_request().unwrap());
    until(|| {
        let snapshot = service.snapshot().unwrap();
        !snapshot.summary_busy && !snapshot.meeting.unwrap().summaries.is_empty()
    });
    assert!(!service.summary_request().unwrap());
    let summarized = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(summarized.metadata.summary_cursor, meeting.entries[0].id);
    assert_eq!(summarized.summaries[0].model, "fixture-model");
    assert!(notes_path.is_file());
    assert!(service.watch_captions(true).unwrap());
    assert!(!service.watch_captions(false).unwrap());
    service
        .configure_captions(CaptionSettings {
            enabled: false,
            ..CaptionSettings::default()
        })
        .unwrap();
    assert!(!service.configuration().unwrap().captions.enabled);
    service.close().unwrap();
    assert!(
        events
            .try_iter()
            .filter(|event| event.name != "configuration")
            .all(|event| !event.payload.to_string().contains(KEY))
    );
}

struct DraftHttp {
    requests: Mutex<Vec<HttpRequest>>,
    in_flight: Option<Sender<()>>,
}

struct Exchange {
    in_flight: Option<Sender<()>>,
    cancelled: Arc<ExchangeCancellation>,
}

#[derive(Default)]
struct ExchangeCancellation {
    closed: Mutex<bool>,
    changed: parking_lot::Condvar,
}

impl HttpCancellation for ExchangeCancellation {
    fn cancel(&self) {
        *self.closed.lock() = true;
        self.changed.notify_all();
    }
}

impl HttpClient for DraftHttp {
    fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope> {
        Arc::new(Scope::default())
    }

    fn prepare(&self, request: HttpRequest) -> lc_meetings::Result<Box<dyn HttpExchange>> {
        self.requests.lock().push(request);
        Ok(Box::new(Exchange {
            in_flight: self.in_flight.clone(),
            cancelled: Arc::default(),
        }))
    }
}

impl HttpExchange for Exchange {
    fn cancellation(&self) -> Arc<dyn HttpCancellation> {
        self.cancelled.clone()
    }

    fn send(self: Box<Self>) -> lc_meetings::Result<HttpResponse> {
        if let Some(in_flight) = self.in_flight {
            in_flight.send(()).unwrap();
            let mut closed = self.cancelled.closed.lock();
            self.cancelled
                .changed
                .wait_while_for(&mut closed, |closed| !*closed, LIMIT);
            assert!(*closed, "model query was not cancelled");
            return Err(lc_meetings::MeetingError::new(
                "cancelled",
                "fixture cancelled",
            ));
        }
        Ok(HttpResponse {
            status: 200,
            headers: vec![],
            body: Box::new(Cursor::new(
                br#"{"data":[{"id":"remote"},{"id":"A"},{"id":"remote"}],"has_more":false}"#,
            )),
        })
    }
}

fn draft_request() -> QueryApiModels {
    QueryApiModels {
        base_url: "http://127.0.0.1/v1".into(),
        api_key: "fixture-draft-key".into(),
        protocol: "responses".into(),
    }
}

#[test]
fn test_model_discovery_uses_unsaved_draft_without_changing_configuration() {
    let root = Scratch::new();
    let http = Arc::new(DraftHttp {
        requests: Mutex::default(),
        in_flight: None,
    });
    let (service, _) = with_options(
        options(root.path()),
        Arc::default(),
        http.clone(),
        None,
        LIMIT,
    );
    let before = service.configuration().unwrap();
    assert_eq!(
        service.api_models(draft_request()).unwrap(),
        ["A", "remote"]
    );
    assert!(
        http.requests.lock()[0]
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("authorization")
                && value == "Bearer fixture-draft-key")
    );
    assert!(service.configuration().unwrap() == before);
    assert!(!root.path().join("data/meeting-settings.json").exists());
}

#[test]
fn shutdown_cancels_http_without_blocking_control_or_admitting_late_queries() {
    let root = Scratch::new();
    let (entered_tx, entered_rx) = bounded(1);
    let http = Arc::new(DraftHttp {
        requests: Mutex::default(),
        in_flight: Some(entered_tx),
    });
    let (service, _) = with_options(
        options(root.path()),
        Arc::default(),
        http.clone(),
        None,
        Duration::from_secs(60),
    );
    service.start(request("captions")).unwrap();
    recording(&service);
    let (done_tx, done_rx) = bounded(1);
    let worker = thread::spawn({
        let service = service.clone();
        move || done_tx.send(service.api_models(draft_request())).unwrap()
    });
    entered_rx.recv_timeout(LIMIT).unwrap();
    end(&service, false);
    service.cancel_api_queries();
    service.cancel_api_queries();
    let result = done_rx.recv_timeout(LIMIT).unwrap().unwrap_err();
    assert_eq!(result.code, "cancelled");
    assert_eq!(result.message, "已取消获取模型列表。");
    assert_eq!(
        service.api_models(draft_request()).unwrap_err().code,
        "cancelled"
    );
    assert_eq!(http.requests.lock().len(), 1);
    service.close().unwrap();
    worker.join().unwrap();
}
