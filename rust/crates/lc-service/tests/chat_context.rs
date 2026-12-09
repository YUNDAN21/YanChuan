use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use lc_meetings::MeetingStore;
use lc_meetings::chat::{
    ChatClient, ChatCoordinator, ChatEvent, ChatHistory, ChatMessage, ChatMessageInput, ChatUpdated,
};
use lc_meetings::chat_context::CompressionCheckpoint;
use lc_meetings::client::{InferenceSettings, SummarySettings};
use lc_pycompat::{JsonOptions, json_dumps};
use lc_service::MeetingSettings;
use lc_service::chat::{ChatLifecycle, DesktopChat};
use parking_lot::Mutex;
use serde_json::{Value, json};

#[path = "../../lc-meetings/tests/support/golden.rs"]
mod golden;

struct Meetings(PathBuf);

impl Meetings {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("lc-g3-context-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for Meetings {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

struct CompressionClient {
    settings: SummarySettings,
    reply: String,
    calls: mpsc::Sender<Vec<ChatMessageInput>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl ChatClient for CompressionClient {
    fn model(&self) -> &str {
        &self.settings.model
    }

    fn chat(&self, messages: &[ChatMessageInput]) -> lc_meetings::Result<String> {
        self.calls.send(messages.to_vec()).unwrap();
        self.release
            .lock()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Ok(self.reply.clone())
    }
}

struct Compaction {
    desktop: DesktopChat,
    configured: mpsc::Receiver<SummarySettings>,
    requests: mpsc::Receiver<Vec<ChatMessageInput>>,
    release: mpsc::Sender<()>,
    events: mpsc::Receiver<ChatEvent>,
}

impl Compaction {
    fn new(reply: &str) -> Self {
        let (configured_tx, configured) = mpsc::channel();
        let (requests_tx, requests) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (events_tx, events) = mpsc::channel();
        let reply = reply.to_owned();
        let gate = Mutex::new(Some(gate));
        let coordinator = ChatCoordinator::new(
            Some(Arc::new(move |event| events_tx.send(event).unwrap())),
            Duration::from_secs(10),
        )
        .unwrap();
        let desktop = DesktopChat::new(
            Arc::new(coordinator),
            Arc::new(move |settings, prompt| {
                let (_, InferenceSettings::Http(settings)) = settings.chat_settings(prompt)? else {
                    panic!("expected HTTP inference settings");
                };
                configured_tx.send(settings.clone()).unwrap();
                Ok(Arc::new(CompressionClient {
                    settings,
                    reply: reply.clone(),
                    calls: requests_tx.clone(),
                    release: Mutex::new(gate.lock().take().expect("one compaction request")),
                }))
            }),
        );
        Self {
            desktop,
            configured,
            requests,
            release,
            events,
        }
    }

    fn finish(&self, response: &Value) -> ChatUpdated {
        self.release.send(()).unwrap();
        loop {
            match self.events.recv_timeout(Duration::from_secs(5)).unwrap() {
                ChatEvent::Updated(update) => {
                    assert_eq!(json!(update.meeting_id), response["meeting_id"]);
                    if update.context.status != "compressing" {
                        assert_eq!(
                            update.context.status, "completed",
                            "{}",
                            update.context.error
                        );
                        assert_eq!(json!(update.context.request_id), response["request_id"]);
                        return update;
                    }
                }
                ChatEvent::Activity(activity) => {
                    assert_eq!(json!(activity.meeting_id), response["meeting_id"]);
                    assert_eq!(json!(activity.request_id), response["request_id"]);
                }
                ChatEvent::Preview(_) => panic!("compression generated a preview"),
            }
        }
    }
}

fn settings() -> MeetingSettings {
    let mut settings = MeetingSettings::default();
    settings.api_profiles[0].model = Some("summary-model".into());
    settings.api_profiles[0].api_key = Some("sk-test-fake-01".into());
    settings.model = Some("summary-model".into());
    let mut chat = settings.api_profiles[0].clone();
    chat.id = "chat".into();
    chat.model = Some("chat-model".into());
    chat.protocol = Some("responses".into());
    settings.api_profiles.push(chat);
    settings
}

fn seed(directory: &Path, count: usize) {
    let history = ChatHistory::open(directory).unwrap();
    for index in 0..count {
        let id = format!("round-{index}");
        history
            .begin(&id, &"历史问题".repeat(100), "old", 0)
            .unwrap();
        history
            .finish(&id, "completed", &"历史回答".repeat(100), "")
            .unwrap();
    }
    history.close().unwrap();
}

#[test]
fn test_compaction_uses_chat_snapshot_while_recording_and_summary_are_independent() {
    let meetings = Meetings::new();
    let fixture = golden::load("lc-meetings", "compression.json");
    let case = golden::case(&fixture, "short");
    let compaction = Compaction::new(case["mock_reply"].as_str().unwrap());
    let store = MeetingStore::create(&meetings.0, "压缩夹具").unwrap();
    store
        .append("before", 0.0, 1.0, "MEETING_ONLY_BEFORE")
        .unwrap();
    let id = json!(store.metadata().unwrap().id);

    let history = ChatHistory::open(store.directory()).unwrap();
    let messages: Vec<ChatMessage> = serde_json::from_value(case["history"].clone()).unwrap();
    let (turns, remainder) = messages.as_chunks::<2>();
    assert!(remainder.is_empty());
    for [user, assistant] in turns {
        history
            .begin(
                &user.request_id,
                &user.text,
                &user.model,
                user.through_entry,
            )
            .unwrap();
        history
            .finish(
                &assistant.request_id,
                &assistant.status,
                &assistant.text,
                &assistant.error,
            )
            .unwrap();
    }
    history.context().begin("earlier").unwrap();
    history
        .context()
        .finish(
            "earlier",
            "completed",
            Some(CompressionCheckpoint {
                summary: case["previous_summary"].as_str().unwrap(),
                through_message: 0,
                model: "old",
            }),
            "",
        )
        .unwrap();
    history.close().unwrap();
    seed(store.directory(), 2);

    let mut settings = settings();
    settings.chat_api_profile = Some("chat".into());
    settings.chat_model = Some("chat-override".into());
    settings.chat_reasoning_effort = Some("high".into());
    settings.chat_context_tokens = case["context_tokens"].as_i64();
    let (request, pin) = compaction.desktop.compress(&store, &settings, &id).unwrap();
    assert_eq!(pin, None);
    let request_messages = compaction
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    settings.chat_model = Some("next-model".into());
    settings.chat_reasoning_effort = Some("low".into());
    settings.chat_context_tokens = Some(8192);
    store
        .append("during", 1.0, 2.0, "MEETING_ONLY_DURING")
        .unwrap();

    let configured = compaction
        .configured
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert_eq!(configured.model, "chat-override");
    assert_eq!(configured.protocol, "responses");
    assert_eq!(configured.reasoning_effort, "high");
    assert_eq!(
        configured.system_prompt.as_bytes(),
        case["system_prompt"].as_str().unwrap().as_bytes()
    );
    assert_eq!(settings.model.as_deref(), Some("summary-model"));
    assert_eq!(
        json_dumps(
            &json!(request_messages),
            JsonOptions {
                ensure_ascii: false,
                ..JsonOptions::default()
            }
        )
        .unwrap()
        .as_bytes(),
        case["request_jsons"][0].as_str().unwrap().as_bytes(),
    );
    assert!(!request_messages[0].content.contains("MEETING_ONLY"));
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    let completed = compaction.finish(&request);
    assert_eq!(completed.context.summary, case["summary"].as_str().unwrap());
    assert_eq!(completed.context.through_message, 2);
    assert_eq!(completed.context.model, "chat-override");
    assert_eq!(completed.messages.len(), 6);
    assert_eq!(
        store.entries(0, None).unwrap().last().unwrap().text,
        "MEETING_ONLY_DURING"
    );
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    compaction.desktop.close().unwrap();
}

#[test]
fn test_compaction_finishes_in_original_meeting_and_memory_persists() {
    let meetings = Meetings::new();
    let first = MeetingStore::create(&meetings.0, "甲").unwrap();
    first.append("early", 0.0, 5.0, "上半段").unwrap();
    first.append("late", 70.0, 75.0, "下半段").unwrap();
    let second = MeetingStore::create(&meetings.0, "乙").unwrap();
    let first_id = json!(first.metadata().unwrap().id);
    seed(first.directory(), 5);

    let compaction = Compaction::new("会议甲的聊天摘要");
    let settings = settings();
    let message = "当前会议已切换，请重新打开上下文设置";
    assert_eq!(
        compaction
            .desktop
            .compress(&second, &MeetingSettings::default(), &first_id)
            .unwrap_err()
            .message,
        message
    );
    assert_eq!(
        compaction
            .desktop
            .reset(&second, &first_id)
            .unwrap_err()
            .message,
        message
    );
    let (request, pin) = compaction
        .desktop
        .compress(&first, &settings, &first_id)
        .unwrap();
    assert_eq!(pin.as_deref(), Some("default"));
    let messages = compaction
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert!(!messages[0].content.contains("上半段"));
    assert!(!messages[0].content.contains("下半段"));
    let before = compaction.desktop.list(Some(&first)).unwrap();
    assert_eq!(before["context"]["status"], "compressing");
    assert_eq!(
        compaction
            .desktop
            .reset(&first, &first_id)
            .unwrap_err()
            .message,
        "请先等待当前问答或压缩完成"
    );

    let directory = first.directory().to_owned();
    first.close().unwrap();
    assert_eq!(
        compaction.desktop.list(Some(&second)).unwrap()["context"]["summary"],
        ""
    );
    assert!(
        !compaction
            .desktop
            .cancel(Some(&second), &request["request_id"])
            .unwrap()
    );
    let completed = compaction.finish(&request);
    assert_eq!(completed.context.through_message, 6);
    assert_eq!(completed.messages.len(), 10);
    assert_eq!(
        compaction.desktop.list(Some(&second)).unwrap()["context"]["summary"],
        ""
    );
    compaction.desktop.close().unwrap();

    let coordinator = Arc::new(ChatCoordinator::new(None, Duration::from_secs(10)).unwrap());
    let reopened = DesktopChat::new(coordinator, Arc::new(|_, _| panic!("constructed a client")));
    let first = MeetingStore::open(&directory).unwrap();
    let list = reopened.list(Some(&first)).unwrap();
    assert_eq!(list["context"]["summary"], "会议甲的聊天摘要");
    let blank = json!("");
    let compact = reopened.usage(Some(&first), &settings, &blank).unwrap();
    assert_eq!(compact["compressed"], true);
    assert_eq!(compact["can_compress"], false);
    let reset = reopened.reset(&first, &first_id).unwrap();
    assert_eq!(reset["error"], "");
    assert_eq!(reset["summary"], "");
    assert_eq!(reset["through_message"], 0);
    assert_eq!(
        reset["revision"].as_i64().unwrap(),
        completed.context.revision + 1
    );
    let expanded = reopened.usage(Some(&first), &settings, &blank).unwrap();
    assert_eq!(expanded["compressed"], false);
    assert_eq!(expanded["can_compress"], true);
    assert!(expanded["history_tokens"].as_u64() > compact["history_tokens"].as_u64());
    assert_eq!(
        reopened.list(Some(&first)).unwrap()["messages"],
        list["messages"]
    );
    assert_eq!(first.metadata().unwrap().summary_cursor, 0);
    reopened.close().unwrap();
}
