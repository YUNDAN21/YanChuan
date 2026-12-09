use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use lc_meetings::MeetingStore;
use lc_meetings::chat::{
    ChatClient, ChatCoordinator, ChatEvent, ChatHistory, ChatMessage, ChatMessageInput,
};
use lc_meetings::chat_context::CompressionCheckpoint;
use lc_meetings::client::InferenceSettings;
use lc_pycompat::{JsonOptions, json_dumps};
use lc_service::MeetingSettings;
use lc_service::chat::{ChatLifecycle, DesktopChat};
use parking_lot::Mutex;
use serde_json::{Value, json};

#[cfg(windows)]
#[path = "../../lc-meetings/tests/support/fake_agent.rs"]
mod fake_agent;
#[path = "../../lc-meetings/tests/support/golden.rs"]
mod golden;

struct Meetings(PathBuf);

impl Meetings {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("lc-g3-chat-{}", uuid::Uuid::new_v4())))
    }

    fn create(&self, title: &str) -> MeetingStore {
        MeetingStore::create(&self.0, title).unwrap()
    }
}

impl Drop for Meetings {
    fn drop(&mut self) {
        if self.0.exists() {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

struct Client {
    model: String,
    reply: String,
    calls: mpsc::Sender<Vec<ChatMessageInput>>,
    release: Option<Mutex<mpsc::Receiver<()>>>,
}

impl ChatClient for Client {
    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[ChatMessageInput]) -> lc_meetings::Result<String> {
        self.calls.send(messages.to_vec()).unwrap();
        if let Some(release) = &self.release {
            release.lock().recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(self.reply.clone())
    }

    fn stream_chat(
        &self,
        messages: &[ChatMessageInput],
        cancelled: &AtomicBool,
        on_delta: Option<&mut dyn FnMut(&str)>,
        _request_id: &str,
    ) -> lc_meetings::Result<String> {
        let answer = self.chat(messages)?;
        if !cancelled.load(Ordering::Acquire)
            && let Some(emit) = on_delta
        {
            emit(&answer);
        }
        Ok(answer)
    }
}

fn settings() -> MeetingSettings {
    let mut settings = MeetingSettings::default();
    settings.api_profiles[0].model = Some("profile-model".into());
    settings.api_profiles[0].api_key = Some("sk-test-fake-01".into());
    settings
}

fn coordinator() -> (Arc<ChatCoordinator>, mpsc::Receiver<ChatEvent>) {
    let (send, receive) = mpsc::channel();
    let observer = Arc::new(move |event| {
        let _ = send.send(event);
    });
    let coordinator = ChatCoordinator::new(Some(observer), Duration::from_secs(10)).unwrap();
    (Arc::new(coordinator), receive)
}

fn wait_completed(
    events: &mpsc::Receiver<ChatEvent>,
    meeting_id: &Value,
    request_id: &Value,
) -> bool {
    let mut saw_preview = false;
    loop {
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            ChatEvent::Updated(update) => {
                assert_eq!(json!(update.meeting_id), *meeting_id);
                let message = update.messages.last().unwrap();
                assert_eq!(json!(message.request_id), *request_id);
                assert!(!message.error.contains("sk-test-fake-01"));
                if message.status != "pending" {
                    assert_eq!(message.status, "completed", "{}", message.error);
                    return saw_preview;
                }
            }
            ChatEvent::Activity(activity) => {
                assert_eq!(json!(activity.meeting_id), *meeting_id);
                assert_eq!(json!(activity.request_id), *request_id);
            }
            ChatEvent::Preview(preview) => {
                assert_eq!(json!(preview.meeting_id), *meeting_id);
                assert_eq!(json!(preview.request_id), *request_id);
                assert_eq!(preview.revision, 1);
                assert!(!preview.text.is_empty());
                saw_preview = true;
            }
        }
    }
}

#[test]
fn test_usage_current_meeting_draft_and_capacity_without_ai() {
    let meetings = Meetings::new();
    let (coordinator, _) = coordinator();
    let chat = DesktopChat::new(
        coordinator,
        Arc::new(|_, _| panic!("usage constructed a client")),
    );
    let mut settings = MeetingSettings::default();
    settings.api_profiles.clear();
    let blank = json!("");
    assert_eq!(
        chat.list(None).unwrap(),
        json!({"meeting_id":null, "messages":[]})
    );
    let empty = chat.usage(None, &settings, &blank).unwrap();
    assert_eq!(empty["meeting_id"], Value::Null);
    assert_eq!(empty["source_tokens"], 0);
    assert_eq!(empty["retrieval_mode"], true);
    assert_eq!(empty["tool_tokens"], 2048);

    let store = meetings.create("用量测试");
    store
        .append("1", 0.0, 5.0, &"中文会议原文".repeat(40))
        .unwrap();
    let before = chat.usage(Some(&store), &settings, &blank).unwrap();
    assert_eq!(before["meeting_id"], store.metadata().unwrap().id);
    assert_eq!(before["source_tokens"], 480);
    assert_eq!(before["retrieval_mode"], false);
    assert_eq!(before["tool_tokens"], 0);
    let draft = chat
        .usage(
            Some(&store),
            &settings,
            &json!("英文 Japanese 中文".repeat(20)),
        )
        .unwrap();
    assert!(draft["estimated_tokens"].as_u64() > before["estimated_tokens"].as_u64());
    assert_eq!(
        draft
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "meeting_id",
            "source_tokens",
            "retrieval_mode",
            "estimated_tokens",
            "reserved_tokens",
            "total_tokens",
            "context_tokens",
            "over_budget",
            "meeting_tokens",
            "history_tokens",
            "question_tokens",
            "tool_tokens",
            "can_compress",
            "compressed"
        ]
    );
    settings.chat_context_tokens = Some(8192);
    let smaller = chat.usage(Some(&store), &settings, &blank).unwrap();
    assert_eq!(smaller["context_tokens"], 8192);
    assert_eq!(smaller["total_tokens"], before["total_tokens"]);
    assert_eq!(chat.list(Some(&store)).unwrap()["messages"], json!([]));
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    chat.close().unwrap();
}

#[test]
fn test_chat_rename_while_recording_and_meeting_switch() {
    let meetings = Meetings::new();
    let original = meetings.create("原名");
    original.rename("新名").unwrap();
    original
        .append("confirmed", 0.0, 1.0, "周五交付🫨")
        .unwrap();

    let (coordinator, events) = coordinator();
    let (calls_tx, calls) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(Some(gate));
    let (configured_tx, configured) = mpsc::channel();
    let chat = DesktopChat::new(
        coordinator,
        Arc::new(move |settings, prompt| {
            let (_, InferenceSettings::Http(inference)) = settings.chat_settings(prompt)? else {
                panic!("expected HTTP inference settings");
            };
            configured_tx.send(inference.clone()).unwrap();
            Ok(Arc::new(Client {
                model: inference.model,
                reply: r#"{"text":"周五。","citations":[0]}"#.into(),
                calls: calls_tx.clone(),
                release: gate.lock().take().map(Mutex::new),
            }))
        }),
    );
    let mut settings = settings();
    let mut profile = settings.api_profiles[0].clone();
    profile.id = "chat".into();
    settings.api_profiles.push(profile);
    settings.chat_api_profile = Some("chat".into());
    settings.chat_model = Some("chosen-chat-model".into());
    settings.chat_reasoning_effort = Some("high".into());
    settings.chat_context_tokens = Some(999_000);

    let question = json!("  何时完成？  ");
    let usage = chat.usage(Some(&original), &settings, &question).unwrap();
    let (request, pin) = chat.send(&original, &settings, &question).unwrap();
    assert_eq!(request["estimated_tokens"], usage["estimated_tokens"]);
    assert_eq!(usage["retrieval_mode"], false);
    assert_eq!(pin, None);
    let inference = configured.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(inference.model, "chosen-chat-model");
    assert_eq!(inference.reasoning_effort, "high");
    let fixture = golden::load("lc-meetings", "meeting_agent.json");
    assert_eq!(
        inference.system_prompt.as_bytes(),
        golden::case(&fixture, "direct")["system_prompt"]
            .as_str()
            .unwrap()
            .as_bytes(),
    );

    let pending = chat
        .usage(Some(&original), &settings, &json!("\u{3000}"))
        .unwrap();
    assert_eq!(pending["estimated_tokens"], request["estimated_tokens"]);
    assert_eq!(pending["question_tokens"], usage["question_tokens"]);
    let messages = calls.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(messages[0].content.contains("新名"));
    assert!(messages[0].content.contains("周五交付🫨"));
    assert!(!messages[0].content.contains("原名"));
    assert!(messages[0].content.ends_with(r#"{"phase": "direct"}"#));

    original.rename("再改名").unwrap();
    original.append("later", 1.0, 2.0, "后来追加").unwrap();
    settings.chat_api_profile = Some("default".into());
    settings.chat_model = Some("next-model".into());
    assert!(
        chat.usage(Some(&original), &settings, &question).unwrap()["estimated_tokens"].as_u64()
            > request["estimated_tokens"].as_u64()
    );

    let other = meetings.create("其他会议");
    let original_dir = original.directory().to_owned();
    original.close().unwrap();
    assert_eq!(chat.list(Some(&other)).unwrap()["messages"], json!([]));
    release.send(()).unwrap();
    assert!(wait_completed(
        &events,
        &request["meeting_id"],
        &request["request_id"]
    ));
    assert_eq!(chat.list(Some(&other)).unwrap()["messages"], json!([]));

    let reopened = MeetingStore::open(&original_dir).unwrap();
    let list = chat.list(Some(&reopened)).unwrap();
    assert_eq!(list["meeting_id"], request["meeting_id"]);
    assert_eq!(list["preview"], Value::Null);
    let answer = &list["messages"][1];
    assert!(answer["text"].as_str().unwrap().starts_with("周五。"));
    assert_eq!(answer["through_entry"], 1);
    assert_eq!(answer["model"], "chosen-chat-model");
    assert_eq!(reopened.metadata().unwrap().summary_cursor, 0);
    chat.close().unwrap();
}

#[test]
fn retrieval_usage_matches_send_and_returns_first_profile_only_on_success() {
    let meetings = Meetings::new();
    let store = meetings.create("长会议");
    store
        .append("confirmed", 0.0, 1.0, &"长会原文".repeat(1500))
        .unwrap();
    let (coordinator, events) = coordinator();
    let (calls_tx, calls) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(Some(gate));
    let chat = DesktopChat::new(
        coordinator,
        Arc::new(move |settings, prompt| {
            let (_, InferenceSettings::Http(inference)) = settings.chat_settings(prompt)? else {
                panic!("expected HTTP inference settings");
            };
            Ok(Arc::new(Client {
                model: inference.model,
                reply: r#"{"mode":"targeted"}"#.into(),
                calls: calls_tx.clone(),
                release: gate.lock().take().map(Mutex::new),
            }))
        }),
    );
    let mut settings = settings();
    settings.chat_context_tokens = Some(8192);
    let question = json!("这次讨论了什么？");
    let usage = chat.usage(Some(&store), &settings, &question).unwrap();
    assert_eq!(usage["retrieval_mode"], true);
    assert_eq!(usage["tool_tokens"], 2048);
    assert_eq!(usage["over_budget"], false);
    assert_eq!(
        usage["total_tokens"].as_u64().unwrap(),
        usage["estimated_tokens"].as_u64().unwrap() + 4096 + 2048
    );
    let mut invalid = settings.clone();
    invalid.selected_api_profile = "missing".into();
    assert_eq!(
        chat.send(&store, &invalid, &Value::Null)
            .unwrap_err()
            .message,
        "聊天 API 已被删除，请重新选择"
    );
    let (request, pin) = chat.send(&store, &settings, &question).unwrap();
    assert_eq!(pin.as_deref(), Some("default"));
    assert_eq!(settings.chat_api_profile, None);
    assert_eq!(request["estimated_tokens"], usage["estimated_tokens"]);
    let first = calls.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(first[0].content.contains(r#""phase": "route""#));
    assert_eq!(
        chat.usage(Some(&store), &settings, &json!("")).unwrap(),
        usage
    );
    let mut legacy = settings.clone();
    legacy.chat_context_tokens = None;
    assert_eq!(
        chat.send(&store, &legacy, &question).unwrap_err().message,
        "当前会议已有问题正在回答"
    );
    assert!(!chat.cancel(Some(&store), &json!(["wrong-type"])).unwrap());
    assert!(!chat.cancel(Some(&store), &json!("wrong-id")).unwrap());
    assert!(chat.cancel(Some(&store), &json!({})).unwrap());
    assert!(!chat.cancel(Some(&store), &Value::Null).unwrap());
    release.send(()).unwrap();
    let invalid_capacity = "'>' not supported between instances of 'int' and 'NoneType'";
    assert_eq!(
        chat.usage(Some(&store), &legacy, &question)
            .unwrap_err()
            .message,
        invalid_capacity
    );
    assert_eq!(
        chat.send(&store, &legacy, &question).unwrap_err().message,
        invalid_capacity
    );
    while let Ok(event) = events.try_recv() {
        if let ChatEvent::Updated(update) = event {
            assert_eq!(json!(update.meeting_id), request["meeting_id"]);
            assert!(
                !update
                    .messages
                    .last()
                    .unwrap()
                    .error
                    .contains("sk-test-fake-01")
            );
        }
    }
    chat.close().unwrap();
}

#[test]
fn test_chat_can_override_an_empty_profile_model_without_changing_summary() {
    let meetings = Meetings::new();
    let store = meetings.create("问答");
    let (coordinator, events) = coordinator();
    let chat = DesktopChat::new(
        coordinator,
        Arc::new(|settings, prompt| {
            let (_, InferenceSettings::Http(inference)) = settings.chat_settings(prompt)? else {
                panic!("expected HTTP inference settings");
            };
            assert_eq!(inference.model, "chat-only");
            assert_eq!(settings.api_profiles[0].model.as_deref(), Some(""));
            Ok(Arc::new(Client {
                model: inference.model,
                reply: String::new(),
                calls: mpsc::channel().0,
                release: None,
            }))
        }),
    );
    let mut settings = settings();
    settings.api_profiles[0].model = Some(String::new());
    settings.chat_model = Some("chat-only".into());
    assert_eq!(
        chat.send(&store, &settings, &Value::Null)
            .unwrap_err()
            .message,
        "'NoneType' object has no attribute 'strip'"
    );
    let (request, _) = chat.send(&store, &settings, &json!("问题")).unwrap();
    wait_completed(&events, &request["meeting_id"], &request["request_id"]);
    assert_eq!(
        chat.list(Some(&store)).unwrap()["messages"][1]["text"],
        "当前会议还没有已确认的转写内容。"
    );
    let directory = store.directory().to_owned();
    let id = store.metadata().unwrap().id;
    chat.forget(&id, &directory).unwrap();
    store.close().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
    chat.close().unwrap();
}

#[test]
fn desktop_requests_use_python_chat_prompt_history_and_memory() {
    let meetings = Meetings::new();
    let fixture = golden::load("lc-meetings", "chat_prompts.json");
    for case in fixture["cases"].as_array().unwrap() {
        let store = meetings.create(case["id"].as_str().unwrap());
        store.append("confirmed", 0.0, 1.0, "原文🙂").unwrap();
        let history = ChatHistory::open(store.directory()).unwrap();
        let records: Vec<ChatMessage> = serde_json::from_value(case["history"].clone()).unwrap();
        let (turns, remainder) = records.as_chunks::<2>();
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
        if let Some(summary) = case["memory"]["summary"].as_str() {
            let through = case["memory"]["through_message"].as_i64().unwrap();
            history.context().begin("fixture").unwrap();
            history
                .context()
                .finish(
                    "fixture",
                    "completed",
                    Some(CompressionCheckpoint {
                        summary,
                        through_message: through,
                        model: "fixture",
                    }),
                    "",
                )
                .unwrap();
        }
        history.close().unwrap();

        let (coordinator, events) = coordinator();
        let (calls_tx, calls) = mpsc::channel();
        let chat = DesktopChat::new(
            coordinator,
            Arc::new(move |_, _| {
                Ok(Arc::new(Client {
                    model: "profile-model".into(),
                    reply: r#"{"text":"回答","citations":[0]}"#.into(),
                    calls: calls_tx.clone(),
                    release: None,
                }))
            }),
        );
        let (request, _) = chat.send(&store, &settings(), &case["question"]).unwrap();
        let mut messages = calls.recv_timeout(Duration::from_secs(5)).unwrap();
        // Strip the direct-answer envelope and normalize the store-specific overview.
        messages[0].content = messages[0]
            .content
            .split_once("\n\n聊天与问题：\n")
            .unwrap()
            .1
            .replace(
                &overview_json_string(&store.reference_snapshot().unwrap().overview()),
                &overview_json_string(case["meeting_context"].as_str().unwrap()),
            );
        let last = messages.last_mut().unwrap();
        last.content
            .truncate(last.content.rfind("\n\n查阅任务（JSON）：\n").unwrap());
        assert_eq!(
            json_dumps(
                &json!(messages),
                JsonOptions {
                    ensure_ascii: false,
                    ..JsonOptions::default()
                }
            )
            .unwrap()
            .as_bytes(),
            case["messages_json"].as_str().unwrap().as_bytes(),
        );
        wait_completed(&events, &request["meeting_id"], &request["request_id"]);
        chat.close().unwrap();
    }
}

fn overview_json_string(overview: &str) -> String {
    json_dumps(
        &json!(overview),
        JsonOptions {
            ensure_ascii: false,
            ..JsonOptions::default()
        },
    )
    .unwrap()
}

#[cfg(windows)]
#[test]
fn desktop_chat_uses_local_agent_profile_for_answer_and_compaction() {
    use lc_meetings::agent_process::WindowsAgentProcessSpawner;
    use lc_meetings::chat_context::COMPACTION_PROMPT;
    use lc_meetings::client::create_chat_client;
    use lc_meetings::http_transport::WinHttpClient;
    use lc_meetings::meeting_agent::AGENT_PROMPT;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };

    // SAFETY: Set the inherited error mode for this test process and its fixture children.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }
    for agent in ["codex", "agy"] {
        let meetings = Meetings::new();
        let store = meetings.create("本地问答");
        store.append("one", 0.0, 1.0, "已确认周五交付。").unwrap();
        let meeting_id = json!(store.metadata().unwrap().id);
        let executable = meetings.0.join(format!("{agent}.exe"));
        std::fs::copy(fake_agent::fake_agent(), &executable).unwrap();
        let reply = executable.with_extension("reply.json");
        std::fs::write(&reply, r#"{"text":"周五交付。","citations":[0]}"#).unwrap();

        let history = ChatHistory::open(store.directory()).unwrap();
        for id in ["first", "second"] {
            history
                .begin(id, &"历史问题。".repeat(100), "old", 1)
                .unwrap();
            history
                .finish(id, "completed", &"历史答复。".repeat(100), "")
                .unwrap();
        }
        history.close().unwrap();

        let mut settings = settings();
        let mut profile = settings.api_profiles[0].clone();
        profile.id = "local".into();
        profile.connection = agent.into();
        profile.executable = Some(executable.to_str().unwrap().into());
        profile.api_key = None;
        profile.base_url = None;
        settings.api_profiles.push(profile);
        settings.chat_api_profile = Some("local".into());
        settings.chat_model = Some("fixture-chat-model".into());
        settings.chat_reasoning_effort = Some("high".into());

        let (coordinator, events) = coordinator();
        let (inference_tx, inference_rx) = mpsc::channel();
        let chat = DesktopChat::new(
            coordinator,
            Arc::new(move |settings, prompt| {
                let (id, inference) = settings.chat_settings(prompt)?;
                assert_eq!(id, "local");
                let InferenceSettings::LocalAgent(local) = &inference else {
                    panic!("expected local inference settings");
                };
                inference_tx.send(local.clone()).unwrap();
                Ok(create_chat_client(
                    inference,
                    Arc::new(WinHttpClient),
                    Arc::new(WindowsAgentProcessSpawner),
                )?)
            }),
        );
        let (sent, pin) = chat.send(&store, &settings, &json!("何时交付？")).unwrap();
        assert_eq!(pin, None);
        assert!(wait_completed(&events, &meeting_id, &sent["request_id"]));
        let sent_settings = inference_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(sent_settings.agent, agent);
        assert_eq!(sent_settings.model, "fixture-chat-model");
        assert_eq!(sent_settings.reasoning_effort, "high");
        assert_eq!(
            sent_settings.system_prompt.as_bytes(),
            AGENT_PROMPT.as_bytes()
        );
        let original = chat.list(Some(&store)).unwrap();
        assert_eq!(
            original["messages"][5]["text"],
            "周五交付。\n\n来源：[00:00:00–00:00:01]"
        );
        assert!(original["preview"].is_null());

        // The default fixture response is short plain text, as expected by compression.
        std::fs::remove_file(&reply).unwrap();
        let (compress, pin) = chat.compress(&store, &settings, &meeting_id).unwrap();
        assert_eq!(pin, None);
        let compressed_settings = inference_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(compressed_settings.agent, agent);
        assert_eq!(compressed_settings.model, sent_settings.model);
        assert_eq!(
            compressed_settings.system_prompt.as_bytes(),
            COMPACTION_PROMPT.as_bytes()
        );
        let context = loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                ChatEvent::Updated(update) if update.context.status != "compressing" => {
                    assert_eq!(json!(update.meeting_id), meeting_id);
                    assert_eq!(json!(update.context.request_id), compress["request_id"]);
                    break update.context;
                }
                ChatEvent::Preview(_) => panic!("compression generated a preview"),
                _ => {}
            }
        };
        assert_eq!(context.status, "completed", "{}", context.error);
        assert_eq!(context.summary, "合成结果");
        assert_eq!(context.through_message, 2);
        assert_eq!(
            chat.list(Some(&store)).unwrap()["messages"],
            original["messages"]
        );
        assert_eq!(store.metadata().unwrap().summary_cursor, 0);
        chat.close().unwrap();
    }
}
