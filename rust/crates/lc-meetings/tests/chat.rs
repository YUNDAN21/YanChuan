mod common;
#[cfg(windows)]
#[path = "support/fake_agent.rs"]
mod fake_agent;
#[path = "support/golden.rs"]
mod golden;

use lc_meetings::chat::*;
use lc_meetings::chat_context::*;
use lc_meetings::store::MeetingContextSnapshot;
use lc_meetings::{MeetingError, MeetingStore, Result};
use lc_pycompat::{JsonOptions, json_dumps};
use serde_json::{Value, json};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

fn dump(value: &Value) -> String {
    json_dumps(
        value,
        JsonOptions {
            ensure_ascii: false,
            ..Default::default()
        },
    )
    .unwrap()
}

struct Client {
    text: String,
    fail: bool,
    calls: Mutex<Vec<Vec<ChatMessageInput>>>,
    released: Mutex<bool>,
    ready: Condvar,
    entered: AtomicBool,
    returned: AtomicBool,
}

impl Client {
    fn new(text: &str, blocked: bool, fail: bool) -> Arc<Self> {
        Arc::new(Self {
            text: text.into(),
            fail,
            calls: Mutex::new(Vec::new()),
            released: Mutex::new(!blocked),
            ready: Condvar::new(),
            entered: AtomicBool::new(false),
            returned: AtomicBool::new(false),
        })
    }

    fn answer() -> Arc<Self> {
        Self::new("周五交付。[00:00:03]", false, false)
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.ready.notify_all();
    }

    fn wait_entered(&self) {
        wait(|| self.entered.load(Ordering::Acquire));
    }

    fn wait_returned(&self) {
        wait(|| self.returned.load(Ordering::Acquire));
    }
}

impl ChatClient for Client {
    fn model(&self) -> &str {
        "question-model"
    }

    fn chat(&self, messages: &[ChatMessageInput]) -> Result<String> {
        self.calls.lock().unwrap().push(messages.to_vec());
        self.entered.store(true, Ordering::Release);
        let (released, _) = self
            .ready
            .wait_timeout_while(self.released.lock().unwrap(), Duration::from_secs(3), |v| {
                !*v
            })
            .unwrap();
        assert!(*released, "blocked fixture was never released");
        self.returned.store(true, Ordering::Release);
        if self.fail {
            Err(MeetingError::request_failed("private-secret response body"))
        } else {
            Ok(self.text.clone())
        }
    }
}

fn wait(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        assert!(Instant::now() < deadline, "fixture deadline");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn coordinator() -> ChatCoordinator {
    ChatCoordinator::new(None, Duration::from_secs(180)).unwrap()
}

fn send(
    coordinator: &ChatCoordinator,
    store: &MeetingStore,
    snapshot: &MeetingContextSnapshot,
    question: &str,
    client: Arc<dyn ChatClient>,
    capacity: usize,
) -> Result<ChatSendResult> {
    coordinator.send(
        ChatRequest {
            directory: store.directory(),
            question,
            snapshot,
            reference: None,
            context_tokens: capacity,
            answer: None,
        },
        client,
    )
}

fn ask(
    coordinator: &ChatCoordinator,
    store: &MeetingStore,
    question: &str,
    client: Arc<dyn ChatClient>,
) -> Result<ChatSendResult> {
    send(
        coordinator,
        store,
        &store.context_snapshot()?,
        question,
        client,
        272000,
    )
}

fn seed(store: &MeetingStore, count: usize) -> Vec<ChatMessage> {
    let history = ChatHistory::open(store.directory()).unwrap();
    for index in 0..count {
        let id = format!("r{index}");
        history
            .begin(
                &id,
                &format!("问题{index}：{}", "保留用户需求。".repeat(40)),
                "fixture",
                0,
            )
            .unwrap();
        history
            .finish(
                &id,
                "completed",
                &format!("回答{index}：{}", "原始讨论细节。".repeat(40)),
                "",
            )
            .unwrap();
    }
    history.messages().unwrap()
}

fn status(coordinator: &ChatCoordinator, store: &MeetingStore) -> String {
    coordinator
        .list(store.directory())
        .unwrap()
        .last()
        .unwrap()
        .status
        .clone()
}

fn usage(
    snapshot: &MeetingContextSnapshot,
    history: &[ChatMessage],
    question: &str,
    memory: Option<&ChatContext>,
) -> ChatUsage {
    chat_context_usage(
        &snapshot.content,
        history,
        question,
        272000,
        memory,
        CHAT_SYSTEM_PROMPT,
        0,
    )
}

#[test]
fn chat_prompts_match_python_fixture_bytes() {
    let fixture = golden::load("lc-meetings", "chat_prompts.json");
    for c in fixture["cases"].as_array().unwrap() {
        let history: Vec<ChatMessage> = serde_json::from_value(c["history"].clone()).unwrap();
        let memory = ChatContext {
            summary: c["memory"]["summary"].as_str().unwrap_or("").into(),
            through_message: c["memory"]["through_message"].as_i64().unwrap_or(0),
            model: String::new(),
            updated_at: String::new(),
            status: "idle".into(),
            request_id: String::new(),
            error: String::new(),
            revision: 0,
        };
        let messages = build_chat_messages(
            c["meeting_context"].as_str().unwrap(),
            &history,
            c["question"].as_str().unwrap(),
            Some(&memory),
        );
        assert_eq!(
            dump(&json!(messages)).as_bytes(),
            c["messages_json"].as_str().unwrap().as_bytes()
        );
        assert_eq!(
            CHAT_SYSTEM_PROMPT.as_bytes(),
            c["system_prompt"].as_str().unwrap().as_bytes()
        );
        assert_eq!(
            estimate_tokens(&messages, CHAT_SYSTEM_PROMPT),
            c["estimated_tokens"].as_u64().unwrap() as usize
        );
    }
}

#[test]
fn compression_matches_python_fixture_bytes() {
    let fixture = golden::load("lc-meetings", "compression.json");
    for c in fixture["cases"].as_array().unwrap() {
        let history: Vec<ChatMessage> = serde_json::from_value(c["history"].clone()).unwrap();
        let client = Client::new(c["mock_reply"].as_str().unwrap(), false, false);
        let result = compress_messages(
            client.as_ref(),
            &history.iter().collect::<Vec<_>>(),
            c["previous_summary"].as_str().unwrap(),
            c["context_tokens"].as_u64().unwrap() as usize,
            &AtomicBool::new(false),
            "fixture",
        )
        .unwrap();
        assert_eq!(result.as_bytes(), c["summary"].as_str().unwrap().as_bytes());
        assert_eq!(
            COMPACTION_PROMPT.as_bytes(),
            c["system_prompt"].as_str().unwrap().as_bytes()
        );
        let calls = client.calls.lock().unwrap();
        let expected = c["request_jsons"].as_array().unwrap();
        assert_eq!(calls.len(), expected.len());
        for (call, expected) in calls.iter().zip(expected) {
            assert_eq!(
                dump(&json!(call)).as_bytes(),
                expected.as_str().unwrap().as_bytes()
            );
        }
    }
}

#[test]
fn codepoint_token_budgets_match_python() {
    let fixture = golden::load("lc-meetings", "codepoint_budgets.json");
    for c in fixture["cases"].as_array().unwrap() {
        if let Some(tokens) = c["tokens"].as_u64() {
            let text = c["text"].as_str().unwrap();
            assert_eq!(
                text.chars().count(),
                c["codepoints"].as_u64().unwrap() as usize
            );
            assert_eq!(text_tokens(text), tokens as usize);
        }
    }
}

#[test]
fn test_context_preview_matches_send_and_tracks_pending_and_completed_history() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "上下文").unwrap();
    store.append("a", 0., 8., "讨论下周发布计划。").unwrap();
    let coordinator = coordinator();
    let client = Client::new("周五交付。", true, false);
    let snapshot = store.context_snapshot().unwrap();
    let before = usage(&snapshot, &[], "何时发布？", None);
    let sent = send(
        &coordinator,
        &store,
        &snapshot,
        "何时发布？",
        client.clone(),
        272000,
    )
    .unwrap();
    assert_eq!(before.estimated_tokens, sent.estimated_tokens);
    assert_eq!(before.total_tokens, sent.estimated_tokens + 4096);
    assert!(!before.over_budget);
    assert_eq!(
        usage(
            &snapshot,
            &coordinator.list(store.directory()).unwrap(),
            "",
            None
        ),
        before
    );
    client.release();
    wait(|| status(&coordinator, &store) == "completed");
    let history = coordinator.list(store.directory()).unwrap();
    let after = usage(&snapshot, &history, "", None);
    assert!(after.estimated_tokens > before.estimated_tokens);
    assert!(
        chat_context_usage(
            &snapshot.content,
            &history,
            "",
            1,
            None,
            CHAT_SYSTEM_PROMPT,
            0
        )
        .over_budget
    );
    assert!(
        usage(&snapshot, &history, &"长问题".repeat(100), None).estimated_tokens
            > after.estimated_tokens
    );
    coordinator.close().unwrap();
}

#[test]
fn test_full_context_snapshot_multiturn_and_reopen() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "问答").unwrap();
    let original = format!("{}周五交付", "原文".repeat(8000));
    store.append("a", 3., 8., &original).unwrap();
    let coordinator = coordinator();
    let client = Client::new("周五交付。", true, false);
    let first = ask(&coordinator, &store, "何时交付？", client.clone()).unwrap();
    client.wait_entered();
    store.append("b", 9., 10., "后来补充").unwrap();
    let content = client.calls.lock().unwrap()[0][0].content.clone();
    assert!(!content.contains("后来补充"));
    assert!(content.contains(&original));
    assert!(ask(&coordinator, &store, "重复", client.clone()).is_err());
    client.release();
    wait(|| status(&coordinator, &store) == "completed");
    let second = Client::answer();
    ask(&coordinator, &store, "再说一遍", second.clone()).unwrap();
    wait(|| status(&coordinator, &store) == "completed");
    let calls = second.calls.lock().unwrap();
    assert_eq!(
        calls[0].iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
        ["user", "assistant", "user"]
    );
    assert!(calls[0][0].content.contains("后来补充"));
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    coordinator.close().unwrap();
    let history = ChatHistory::open(store.directory())
        .unwrap()
        .messages()
        .unwrap();
    assert_eq!(history[1].request_id, first.request_id);
    assert_eq!(history.len(), 4);
}

#[test]
fn test_cancel_retry_and_late_answer_cannot_overwrite() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "中断").unwrap();
    let coordinator = coordinator();
    let client = Client::new("迟到", true, false);
    let sent = ask(&coordinator, &store, "问题", client.clone()).unwrap();
    client.wait_entered();
    assert!(
        coordinator
            .cancel(&sent.meeting_id, Some(&sent.request_id))
            .unwrap()
    );
    let newer = Client::answer();
    ask(&coordinator, &store, "重试", newer.clone()).unwrap();
    wait(|| status(&coordinator, &store) == "completed");
    client.release();
    client.wait_returned();
    assert_eq!(newer.calls.lock().unwrap()[0].len(), 1);
    let history = coordinator.list(store.directory()).unwrap();
    assert_eq!(history[1].status, "cancelled");
    assert_eq!(history[1].text, "");
    coordinator.close().unwrap();
    coordinator
        .forget(&sent.meeting_id, store.directory())
        .unwrap();
}

#[test]
fn test_failures_recovery_and_budget_do_not_advance_summary() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "失败").unwrap();
    let first = coordinator();
    ask(&first, &store, "问题", Client::new("", false, true)).unwrap();
    wait(|| status(&first, &store) == "failed");
    assert!(
        !first.list(store.directory()).unwrap()[1]
            .error
            .contains("private-secret")
    );
    let history = ChatHistory::open(store.directory()).unwrap();
    history.begin("crashed", "意外退出", "model", 0).unwrap();
    history.close().unwrap();
    let resumed = coordinator();
    assert_eq!(status(&resumed, &store), "interrupted");
    let e = send(
        &resumed,
        &store,
        &store.context_snapshot().unwrap(),
        &"内容".repeat(10000),
        Client::answer(),
        8192,
    )
    .unwrap_err();
    assert!(e.message.contains("预算"));
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
}

#[test]
fn chat_client_and_custom_answer_panics_release_request_for_retry() {
    struct PanickingClient;
    impl ChatClient for PanickingClient {
        fn model(&self) -> &str {
            "panic-fixture"
        }

        fn chat(&self, _: &[ChatMessageInput]) -> Result<String> {
            panic!("fixture client panic");
        }
    }

    for custom_answer in [false, true] {
        let dir = common::TestDir::new();
        let store = MeetingStore::create(dir.path(), "问答失败后重试").unwrap();
        let coordinator = coordinator();
        let snapshot = store.context_snapshot().unwrap();
        let (client, answer): (Arc<dyn ChatClient>, Option<Arc<ChatAnswer>>) = if custom_answer {
            (
                Client::answer(),
                Some(Arc::new(|_, _, _| panic!("fixture custom answer panic"))),
            )
        } else {
            (Arc::new(PanickingClient), None)
        };
        let failed = coordinator
            .send(
                ChatRequest {
                    directory: store.directory(),
                    question: "原问题",
                    snapshot: &snapshot,
                    reference: None,
                    context_tokens: 272000,
                    answer,
                },
                client,
            )
            .unwrap();
        wait(|| status(&coordinator, &store) == "failed");
        let retry = ask(&coordinator, &store, "重试", Client::answer()).unwrap();
        wait(|| status(&coordinator, &store) == "completed");
        let history = coordinator.list(store.directory()).unwrap();
        assert_eq!(history[1].request_id, failed.request_id);
        assert_eq!(history[1].status, "failed");
        assert!(history[1].text.is_empty());
        assert_eq!(history[1].error, "聊天请求失败，请检查 API 配置后重试");
        assert_eq!(history[3].request_id, retry.request_id);
        assert_eq!(history[3].text, "周五交付。[00:00:03]");
        assert_eq!(store.metadata().unwrap().summary_cursor, 0);
        coordinator.close().unwrap();
    }
}

#[cfg(windows)]
#[test]
fn fake_local_agents_emit_chat_preview_and_complete_with_citations() {
    use lc_meetings::agent_process::WindowsAgentProcessSpawner;
    use lc_meetings::local_agent::{LocalAgentClient, LocalAgentSettings};
    use lc_meetings::meeting_agent::AGENT_PROMPT;
    use std::sync::mpsc;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };

    // SAFETY: Set the inherited error mode for this test process and its fixture children.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }
    let dir = common::TestDir::new();
    for agent in ["codex", "agy"] {
        let executable = dir.path().join(format!("{agent}.exe"));
        std::fs::copy(fake_agent::fake_agent(), &executable).unwrap();
        let answer = format!("{agent} 核对后确认周五交付。");
        std::fs::write(
            executable.with_extension("reply.json"),
            dump(&json!({"text":answer,"citations":[0]})),
        )
        .unwrap();
        let store = MeetingStore::create(dir.path(), "可核对的会议").unwrap();
        store.append("one", 3.0, 4.0, "确定周五交付").unwrap();
        let reference = store.reference_snapshot().unwrap();
        let client = LocalAgentClient::new(
            LocalAgentSettings {
                agent: agent.into(),
                executable: executable.to_str().unwrap().into(),
                model: "fixture-model".into(),
                system_prompt: AGENT_PROMPT.into(),
                reasoning_effort: "default".into(),
                timeout: Duration::from_secs(5),
            },
            Arc::new(WindowsAgentProcessSpawner),
        )
        .unwrap();
        let (send, events) = mpsc::channel();
        let coordinator = ChatCoordinator::new(
            Some(Arc::new(move |event| {
                let _ = send.send(event);
            })),
            Duration::from_secs(10),
        )
        .unwrap();
        let sent = coordinator
            .send(
                ChatRequest {
                    directory: store.directory(),
                    question: "何时交付？",
                    snapshot: &store.context_snapshot().unwrap(),
                    reference: Some(reference),
                    context_tokens: 272000,
                    answer: None,
                },
                Arc::new(client),
            )
            .unwrap();
        let mut previews = 0;
        loop {
            match events.recv_timeout(Duration::from_secs(6)).unwrap() {
                ChatEvent::Preview(preview) => {
                    previews += 1;
                    assert_eq!(preview.request_id, sent.request_id);
                    assert_eq!(preview.meeting_id, sent.meeting_id);
                    assert_eq!(preview.revision, 1);
                    assert_eq!(preview.text, answer);
                }
                ChatEvent::Updated(update) => {
                    let message = update.messages.last().unwrap();
                    if message.status != "pending" {
                        assert_eq!(message.status, "completed", "{agent}: {}", message.error);
                        assert_eq!(
                            message.text,
                            format!("{answer}\n\n来源：[00:00:03–00:00:04]")
                        );
                        break;
                    }
                }
                ChatEvent::Activity(_) => {}
            }
        }
        assert_eq!(previews, 1);
        assert_eq!(store.metadata().unwrap().summary_cursor, 0);
        coordinator.close().unwrap();
    }
}

#[test]
fn test_observer_failure_and_close_preserve_interrupted_message() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "收尾").unwrap();
    let client = Client::new("迟到", true, false);
    let coordinator = ChatCoordinator::new(
        Some(Arc::new(|_| panic!("fixture observer failure"))),
        Duration::from_secs(180),
    )
    .unwrap();
    let sent = ask(&coordinator, &store, "问题", client.clone()).unwrap();
    client.wait_entered();
    coordinator.close().unwrap();
    assert_eq!(
        ChatHistory::open(store.directory())
            .unwrap()
            .messages()
            .unwrap()[1]
            .status,
        "interrupted"
    );
    client.release();
    client.wait_returned();
    coordinator
        .forget(&sent.meeting_id, store.directory())
        .unwrap();
}

#[test]
fn test_compress_retains_recent_turns_full_meeting_and_original_messages() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "压缩").unwrap();
    store
        .append(
            "meeting",
            0.,
            3.,
            &"MEETING-ONLY 原文保持完整。".repeat(200),
        )
        .unwrap();
    let original = seed(&store, 5);
    let coordinator = coordinator();
    let compressor = Client::new("早期对话：用户要求周五交付，并保留时间戳。", false, false);
    let snapshot = store.context_snapshot().unwrap();
    let before = usage(&snapshot, &original, "", None);
    coordinator
        .compress(
            store.directory(),
            &snapshot.meeting_id,
            compressor.clone(),
            272000,
        )
        .unwrap();
    wait(|| coordinator.context(store.directory()).unwrap().status == "completed");
    let memory = coordinator.context(store.directory()).unwrap();
    assert_eq!(memory.through_message, original[5].id);
    assert_eq!(coordinator.list(store.directory()).unwrap(), original);
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    assert!(!dump(&json!(*compressor.calls.lock().unwrap())).contains("MEETING-ONLY"));
    let after = usage(&snapshot, &original, "", Some(&memory));
    assert!(after.total_tokens < before.total_tokens);
    assert_eq!(after.meeting_tokens, before.meeting_tokens);
    let messages = build_chat_messages(&snapshot.content, &original, "继续", Some(&memory));
    assert_eq!(
        messages.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
        ["user", "assistant", "user", "assistant", "user"]
    );
    let reference: Value =
        serde_json::from_str(messages[0].content.split_once("\n\n用户问题：").unwrap().0).unwrap();
    assert_eq!(reference["meeting_reference"], snapshot.content);
    assert!(messages[0].content.contains("早期对话"));
    assert!(!messages.iter().any(|m| m.content.contains("问题0：")));
    let sent = ask(&coordinator, &store, "继续", Client::answer()).unwrap();
    assert_eq!(
        sent.estimated_tokens,
        usage(&snapshot, &original, "继续", Some(&memory)).estimated_tokens
    );
    wait(|| status(&coordinator, &store) == "completed");
    let restarted = ChatCoordinator::new(None, Duration::from_secs(180)).unwrap();
    assert_eq!(
        restarted.context(store.directory()).unwrap().summary,
        memory.summary
    );
    restarted
        .reset_context(store.directory(), &snapshot.meeting_id)
        .unwrap();
    assert!(
        restarted
            .context(store.directory())
            .unwrap()
            .summary
            .is_empty()
    );
    assert_eq!(
        restarted.list(store.directory()).unwrap().len(),
        original.len() + 2
    );
}

#[test]
fn test_failed_compaction_keeps_previous_checkpoint_and_raw_history() {
    for (text, fail) in [("", true), ("", false), ("long", false)] {
        let dir = common::TestDir::new();
        let store = MeetingStore::create(dir.path(), "失败").unwrap();
        let original = seed(&store, 5);
        let history = ChatHistory::open(store.directory()).unwrap();
        history.context().begin("previous").unwrap();
        history
            .context()
            .finish(
                "previous",
                "completed",
                Some(CompressionCheckpoint {
                    summary: "旧摘要",
                    through_message: 2,
                    model: "old",
                }),
                "",
            )
            .unwrap();
        history.close().unwrap();
        let coordinator = coordinator();
        let text = if text == "long" {
            "长".repeat(5000)
        } else {
            text.to_owned()
        };
        coordinator
            .compress(
                store.directory(),
                &store.metadata().unwrap().id,
                Client::new(&text, false, fail),
                272000,
            )
            .unwrap();
        wait(|| coordinator.context(store.directory()).unwrap().status == "failed");
        let context = coordinator.context(store.directory()).unwrap();
        assert_eq!(context.summary, "旧摘要");
        assert_eq!(context.through_message, 2);
        assert!(!context.error.contains("secret"));
        assert_eq!(coordinator.list(store.directory()).unwrap(), original);
    }
}

#[test]
fn test_recovery_and_short_history() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "恢复").unwrap();
    seed(&store, 2);
    let history = ChatHistory::open(store.directory()).unwrap();
    history.context().begin("crashed").unwrap();
    history.close().unwrap();
    let coordinator = coordinator();
    assert_eq!(
        coordinator.context(store.directory()).unwrap().status,
        "interrupted"
    );
    assert!(
        coordinator
            .compress(
                store.directory(),
                &store.metadata().unwrap().id,
                Client::answer(),
                272000
            )
            .unwrap_err()
            .message
            .contains("最近两轮")
    );
}

#[test]
fn test_large_history_batches_cover_every_character_with_bounded_inputs() {
    let mut history = vec![
        ("user", "中文问题".repeat(5000)),
        ("assistant", "answer\n".repeat(3000)),
    ];
    history.extend((0..400).map(|_| ("user", "短".to_owned())));
    let history: Vec<_> = history
        .into_iter()
        .map(|(role, text)| ChatMessage {
            id: 0,
            request_id: String::new(),
            role: role.into(),
            text,
            status: "completed".into(),
            error: String::new(),
            model: String::new(),
            created_at: String::new(),
            through_entry: 0,
        })
        .collect();
    let client = Client::new("保留关键结论。", false, false);
    let result = compress_messages(
        client.as_ref(),
        &history.iter().collect::<Vec<_>>(),
        "之前的摘要",
        8192,
        &AtomicBool::new(false),
        "fixture",
    )
    .unwrap();
    assert_eq!(result, client.text);
    let calls = client.calls.lock().unwrap();
    assert!(calls.len() > 2);
    let mut all_text = String::new();
    for call in calls.iter() {
        let content = &call[0].content;
        assert!(text_tokens(COMPACTION_PROMPT) + text_tokens(content) + 24 <= 4096);
        let payload: Value = serde_json::from_str(content).unwrap();
        for item in payload["older_chat_messages"].as_array().unwrap() {
            all_text.push_str(item["text"].as_str().unwrap());
        }
    }
    assert_eq!(
        all_text,
        history.iter().map(|m| m.text.as_str()).collect::<String>()
    );
    assert_eq!(
        serde_json::from_str::<Value>(&calls[0][0].content).unwrap()["previous_chat_summary"],
        "之前的摘要"
    );
}

#[test]
fn test_existing_context_database_ignores_removed_range_columns() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "旧配置").unwrap();
    ChatHistory::open(store.directory())
        .unwrap()
        .close()
        .unwrap();
    let db = rusqlite::Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
    db.execute_batch("ALTER TABLE chat_context ADD COLUMN range_start REAL; ALTER TABLE chat_context ADD COLUMN range_end REAL; UPDATE chat_context SET range_start=60,range_end=120;").unwrap();
    let reopened = ChatHistory::open(store.directory()).unwrap();
    let context = json!(reopened.context().snapshot().unwrap());
    assert!(context.get("range_start").is_none());
    assert!(context.get("range_end").is_none());
    reopened.context().begin("r").unwrap();
    reopened
        .context()
        .finish(
            "r",
            "completed",
            Some(CompressionCheckpoint {
                summary: "摘要",
                through_message: 2,
                model: "model",
            }),
            "",
        )
        .unwrap();
    reopened.context().reset().unwrap();
    let ranges: (f64, f64) = db
        .query_row("SELECT range_start,range_end FROM chat_context", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(ranges, (60., 120.));
}
#[test]
fn test_progress_updates_carry_activity_without_resending_history() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "进度").unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let coordinator = ChatCoordinator::new(
        Some({
            let events = events.clone();
            Arc::new(move |event| events.lock().unwrap().push(event))
        }),
        Duration::from_secs(180),
    )
    .unwrap();
    let client = Client::new("回答", true, false);
    let answer: Arc<ChatAnswer> = {
        let client = client.clone();
        Arc::new(move |messages, _, progress| {
            progress("正在搜索会议原文…");
            client.chat(messages)
        })
    };
    let snapshot = store.context_snapshot().unwrap();
    let request = coordinator
        .send(
            ChatRequest {
                directory: store.directory(),
                question: "问题",
                snapshot: &snapshot,
                reference: None,
                context_tokens: 272000,
                answer: Some(answer),
            },
            client.clone(),
        )
        .unwrap();
    wait(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ChatEvent::Activity(_)))
    });
    {
        let events = events.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, ChatEvent::Updated(_)))
                .count(),
            1
        );
        let activity = events
            .iter()
            .find_map(|e| {
                if let ChatEvent::Activity(a) = e {
                    Some(a)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(activity.meeting_id, snapshot.meeting_id);
        assert_eq!(activity.request_id, request.request_id);
        assert_eq!(activity.activity, "正在搜索会议原文…");
    }
    client.release();
    wait(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ChatEvent::Updated(_)))
            .count()
            == 2
    });
    let events = events.lock().unwrap();
    let ChatEvent::Updated(last) = events.last().unwrap() else {
        panic!("missing final update")
    };
    assert_eq!(
        last.messages
            .iter()
            .map(|m| m.status.as_str())
            .collect::<Vec<_>>(),
        ["completed", "completed"]
    );
}

#[test]
fn test_unsaved_result_releases_meeting_and_recovers_pending_row() {
    for compression in [false, true] {
        let dir = common::TestDir::new();
        let store = MeetingStore::create(dir.path(), "写库失败").unwrap();
        let id = store.metadata().unwrap().id;
        if compression {
            seed(&store, 5);
        }
        let events = Arc::new(Mutex::new(Vec::new()));
        let coordinator = ChatCoordinator::new(
            Some({
                let events = events.clone();
                Arc::new(move |event| events.lock().unwrap().push(event))
            }),
            Duration::from_secs(180),
        )
        .unwrap();
        let client = Client::new("摘要", true, false);
        if compression {
            coordinator
                .compress(store.directory(), &id, client.clone(), 272000)
                .unwrap();
        } else {
            ask(&coordinator, &store, "问题", client.clone()).unwrap();
        }
        client.wait_entered();
        let db = rusqlite::Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
        // Abort the actual terminal SQL write; reads and the next recovery remain usable.
        let table = if compression {
            "chat_context"
        } else {
            "chat_message"
        };
        db.execute_batch(&format!("CREATE TRIGGER fail_terminal BEFORE UPDATE ON {table} WHEN NEW.status='completed' BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;")).unwrap();
        client.release();
        wait(|| {
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, ChatEvent::Updated(_)))
                .count()
                == 2
        });
        {
            let events = events.lock().unwrap();
            let ChatEvent::Updated(published) = events.last().unwrap() else {
                panic!("missing failure update")
            };
            if compression {
                assert_eq!(published.context.status, "interrupted");
                assert_eq!(
                    published.context.error,
                    "压缩结果未能保存，原上下文已保留，可重新压缩"
                );
            } else {
                assert_eq!(published.messages.last().unwrap().status, "failed");
                assert_eq!(
                    published.messages.last().unwrap().error,
                    "回答未能保存到会议记录，请重试"
                );
            }
        }
        db.execute_batch("DROP TRIGGER fail_terminal").unwrap();
        assert!(!coordinator.cancel(&id, None).unwrap());
        if compression {
            assert_eq!(
                coordinator.context(store.directory()).unwrap().status,
                "interrupted"
            );
            coordinator
                .compress(
                    store.directory(),
                    &id,
                    Client::new("重试摘要", false, false),
                    272000,
                )
                .unwrap();
            wait(|| coordinator.context(store.directory()).unwrap().status == "completed");
        } else {
            assert_eq!(status(&coordinator, &store), "interrupted");
            ask(&coordinator, &store, "重试", Client::answer()).unwrap();
            wait(|| status(&coordinator, &store) == "completed");
        }
    }
}

#[test]
fn test_cancel_blocks_late_result_and_allows_retry_with_meeting_ownership() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "取消").unwrap();
    let id = store.metadata().unwrap().id;
    seed(&store, 5);
    let events = Arc::new(Mutex::new(Vec::new()));
    let coordinator = ChatCoordinator::new(
        Some({
            let events = events.clone();
            Arc::new(move |event| events.lock().unwrap().push(event))
        }),
        Duration::from_secs(180),
    )
    .unwrap();
    let client = Client::new("迟到摘要", true, false);
    let sent = coordinator
        .compress(store.directory(), &id, client.clone(), 272000)
        .unwrap();
    client.wait_entered();
    assert!(ask(&coordinator, &store, "冲突", Client::answer()).is_err());
    assert!(coordinator.reset_context(store.directory(), &id).is_err());
    assert!(!coordinator.cancel(&id, Some("wrong-request")).unwrap());
    assert!(coordinator.cancel(&id, Some(&sent.request_id)).unwrap());
    assert_eq!(
        coordinator.context(store.directory()).unwrap().status,
        "cancelled"
    );
    coordinator
        .compress(
            store.directory(),
            &id,
            Client::new("重试摘要", false, false),
            272000,
        )
        .unwrap();
    wait(|| coordinator.context(store.directory()).unwrap().status == "completed");
    client.release();
    client.wait_returned();
    assert_eq!(
        coordinator.context(store.directory()).unwrap().summary,
        "重试摘要"
    );
    let events = events.lock().unwrap();
    for e in events.iter() {
        let owner = match e {
            ChatEvent::Updated(v) => &v.meeting_id,
            ChatEvent::Activity(v) => &v.meeting_id,
            ChatEvent::Preview(v) => &v.meeting_id,
        };
        assert_eq!(owner, &id);
    }
    drop(events);
    coordinator.forget(&id, store.directory()).unwrap();
}

#[test]
fn test_cancelled_compression_cannot_finish_a_new_answer() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "任务归属").unwrap();
    let id = store.metadata().unwrap().id;
    let original = seed(&store, 5);
    let coordinator = coordinator();
    let compressor = Client::new("迟到摘要", true, false);
    let old = coordinator
        .compress(store.directory(), &id, compressor.clone(), 272000)
        .unwrap();
    compressor.wait_entered();
    assert!(coordinator.cancel(&id, Some(&old.request_id)).unwrap());
    let answer = Client::new("回答", true, false);
    ask(&coordinator, &store, "追问", answer.clone()).unwrap();
    answer.wait_entered();
    compressor.release();
    compressor.wait_returned();
    assert_eq!(status(&coordinator, &store), "pending");
    assert!(
        coordinator
            .context(store.directory())
            .unwrap()
            .summary
            .is_empty()
    );
    assert!(!coordinator.cancel(&id, Some(&old.request_id)).unwrap());
    answer.release();
    wait(|| status(&coordinator, &store) == "completed");
    assert_eq!(
        coordinator.list(store.directory()).unwrap()[..original.len()],
        original
    );
    assert_eq!(
        coordinator.context(store.directory()).unwrap().status,
        "cancelled"
    );
    coordinator.forget(&id, store.directory()).unwrap();
}

#[test]
fn test_deadline_unblocks_retry_and_drops_late_result() {
    for compression in [false, true] {
        let dir = common::TestDir::new();
        let store = MeetingStore::create(dir.path(), "超时").unwrap();
        let id = store.metadata().unwrap().id;
        if compression {
            seed(&store, 5);
        }
        let coordinator = ChatCoordinator::new(None, Duration::from_millis(80)).unwrap();
        let blocked = Client::new("迟到", true, false);
        if compression {
            coordinator
                .compress(store.directory(), &id, blocked.clone(), 272000)
                .unwrap();
            blocked.wait_entered();
            wait(|| coordinator.context(store.directory()).unwrap().status == "failed");
            assert!(
                coordinator
                    .context(store.directory())
                    .unwrap()
                    .summary
                    .is_empty()
            );
        } else {
            ask(&coordinator, &store, "问题", blocked.clone()).unwrap();
            blocked.wait_entered();
            wait(|| status(&coordinator, &store) == "failed");
            assert!(
                coordinator
                    .list(store.directory())
                    .unwrap()
                    .last()
                    .unwrap()
                    .error
                    .contains("超时")
            );
        }
        ask(&coordinator, &store, "重试", Client::answer()).unwrap();
        wait(|| status(&coordinator, &store) == "completed");
        blocked.release();
        blocked.wait_returned();
        assert_eq!(status(&coordinator, &store), "completed");
        coordinator.forget(&id, store.directory()).unwrap();
    }
}

#[test]
fn test_forget_closes_pending_handles_and_discards_late_result() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "删除").unwrap();
    let id = store.metadata().unwrap().id;
    let coordinator = coordinator();
    let client = Client::new("迟到回答", true, false);
    ask(&coordinator, &store, "问题", client.clone()).unwrap();
    client.wait_entered();
    coordinator.forget(&id, store.directory()).unwrap();
    store.close().unwrap();
    std::fs::remove_dir_all(store.directory()).unwrap();
    client.release();
    client.wait_returned();
    assert!(!store.directory().exists());
}

#[test]
fn test_cross_meeting_tasks_keep_submit_ownership() {
    let dir = common::TestDir::new();
    let one = MeetingStore::create(dir.path(), "第一场").unwrap();
    let two = MeetingStore::create(dir.path(), "第二场").unwrap();
    let coordinator = coordinator();
    let first = Client::new("第一场回答", true, false);
    ask(&coordinator, &one, "问题", first.clone()).unwrap();
    first.wait_entered();
    ask(&coordinator, &two, "问题", Client::answer()).unwrap();
    wait(|| status(&coordinator, &two) == "completed");
    first.release();
    wait(|| status(&coordinator, &one) == "completed");
    assert_eq!(
        coordinator
            .list(one.directory())
            .unwrap()
            .last()
            .unwrap()
            .text,
        "第一场回答"
    );
    assert_eq!(
        coordinator
            .list(two.directory())
            .unwrap()
            .last()
            .unwrap()
            .text,
        "周五交付。[00:00:03]"
    );
}
#[test]
fn test_rename_and_canonical_complete_content() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "旧名称").unwrap();
    let entries: Vec<_> = (0..350)
        .map(|i| {
            store
                .append(
                    &i.to_string(),
                    i as f64,
                    (i + 1) as f64,
                    &format!("第{i}条"),
                )
                .unwrap()
                .unwrap()
        })
        .collect();
    store
        .save_summary(&entries, "**全部结论**", "model")
        .unwrap();
    let directory = store.directory().to_owned();
    store.rename("重命名会议").unwrap();
    assert_eq!(store.directory(), directory);
    let meta: Value =
        serde_json::from_str(&std::fs::read_to_string(directory.join("meeting.json")).unwrap())
            .unwrap();
    assert_eq!(meta["title"], "重命名会议");
    for (kind, name) in [
        ("transcript", "transcript.md"),
        ("summaries", "summaries.md"),
    ] {
        assert_eq!(
            store.content(kind).unwrap(),
            std::fs::read_to_string(directory.join(name))
                .unwrap()
                .replace("\r\n", "\n")
        );
    }
    let content = store.content("all").unwrap();
    assert!(content.contains("第349条") && content.contains("全部结论"));
    assert!(content.contains("[00:05:49–00:05:50]"));
    assert!(store.rename(" \n ").is_err());
    store.close().unwrap();
    assert_eq!(
        MeetingStore::open(&directory)
            .unwrap()
            .metadata()
            .unwrap()
            .title,
        "重命名会议"
    );
}

#[test]
fn test_heartbeat_reports_elapsed_time_and_does_not_extend_deadline() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "等待").unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let coordinator = ChatCoordinator::new(
        Some({
            let events = events.clone();
            Arc::new(move |event| events.lock().unwrap().push(event))
        }),
        Duration::from_millis(5500),
    )
    .unwrap();
    let snapshot = store.context_snapshot().unwrap();
    let answer: Arc<ChatAnswer> = Arc::new(|_, cancelled, progress| {
        progress("正在查阅…");
        let end = Instant::now() + Duration::from_secs(7);
        while !cancelled.load(Ordering::Acquire) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok("迟到回答".into())
    });
    let start = Instant::now();
    coordinator
        .send(
            ChatRequest {
                directory: store.directory(),
                question: "问题",
                snapshot: &snapshot,
                reference: None,
                context_tokens: 272000,
                answer: Some(answer),
            },
            Client::answer(),
        )
        .unwrap();
    while status(&coordinator, &store) == "pending" {
        assert!(start.elapsed() < Duration::from_secs(7));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(status(&coordinator, &store), "failed");
    assert!(start.elapsed() < Duration::from_secs(7));
    let events = events.lock().unwrap();
    assert!(events.iter().any(
        |e| matches!(e,ChatEvent::Activity(a) if a.activity.contains("正在查阅…（已等待 5 秒）"))
    ));
    drop(events);
    coordinator
        .forget(&snapshot.meeting_id, store.directory())
        .unwrap();
}

#[test]
fn streaming_preview_revisions_belong_to_the_active_request() {
    struct Streaming {
        first: AtomicBool,
        release: AtomicBool,
    }
    impl ChatClient for Streaming {
        fn model(&self) -> &str {
            "fixture"
        }
        fn chat(&self, _: &[ChatMessageInput]) -> Result<String> {
            unreachable!()
        }
        fn stream_chat(
            &self,
            _: &[ChatMessageInput],
            cancelled: &AtomicBool,
            mut on_delta: Option<&mut dyn FnMut(&str)>,
            _: &str,
        ) -> Result<String> {
            let delta = on_delta.as_mut().unwrap();
            delta(r#"{"text":"第一段"#);
            self.first.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(3);
            while !self.release.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(90));
            delta("第二段");
            if cancelled.load(Ordering::Acquire) {
                return Err(MeetingError::new("cancelled", "已取消"));
            }
            Ok(r#"{"text":"最终正文","citations":[0]}"#.into())
        }
    }
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "预览").unwrap();
    store.append("a", 0., 1., "确认内容").unwrap();
    let reference = store.reference_snapshot().unwrap();
    let snapshot = MeetingContextSnapshot {
        meeting_id: reference.meeting_id.clone(),
        through_entry: reference.through_entry,
        content: reference.overview(),
    };
    let events = Arc::new(Mutex::new(Vec::new()));
    let coordinator = ChatCoordinator::new(
        Some({
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        }),
        Duration::from_secs(180),
    )
    .unwrap();
    let client = Arc::new(Streaming {
        first: AtomicBool::new(false),
        release: AtomicBool::new(false),
    });
    let sent = coordinator
        .send(
            ChatRequest {
                directory: store.directory(),
                question: "问题",
                snapshot: &snapshot,
                reference: Some(reference.clone()),
                context_tokens: 272000,
                answer: None,
            },
            client.clone(),
        )
        .unwrap();
    wait(|| client.first.load(Ordering::Acquire));
    let preview = coordinator
        .snapshot(store.directory(), &snapshot.meeting_id)
        .unwrap()
        .preview
        .unwrap();
    assert_eq!(preview.text, "第一段");
    assert_eq!(preview.revision, 1);
    assert_eq!(preview.request_id, sent.request_id);
    assert_eq!(preview.meeting_id, snapshot.meeting_id);
    client.release.store(true, Ordering::Release);
    wait(|| status(&coordinator, &store) == "completed");
    wait(|| {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ChatEvent::Preview(_)))
            .count()
            == 2
    });
    let previews: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            ChatEvent::Preview(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(previews[1].text, "第一段第二段");
    assert_eq!(previews[1].revision, 2);
    assert!(
        coordinator
            .snapshot(store.directory(), &snapshot.meeting_id)
            .unwrap()
            .preview
            .is_none()
    );
    assert_eq!(
        coordinator
            .list(store.directory())
            .unwrap()
            .last()
            .unwrap()
            .text,
        "最终正文\n\n来源：[00:00:00–00:00:01]"
    );
    let expected =
        lc_meetings::meeting_agent::MeetingAgent::new(reference, None, 272000, 256, true)
            .input_usage(&build_chat_messages(&snapshot.content, &[], "问题", None));
    assert_eq!(sent.estimated_tokens, expected.estimated_tokens);
}

#[test]
fn test_snapshot_remains_stable_after_append_and_model_cancel_stops_next_call() {
    use lc_meetings::meeting_agent::{AnswerCallbacks, MeetingAgent};
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "snapshot").unwrap();
    store.append("a", 0., 1., "原始内容").unwrap();
    let source = store.reference_snapshot().unwrap();
    assert!(Arc::ptr_eq(&source, &store.reference_snapshot().unwrap()));
    store.append("b", 1., 2., "后来追加").unwrap();
    assert_eq!(source.chunks.len(), 1);
    assert_eq!(store.reference_snapshot().unwrap().chunks.len(), 2);
    let client = Client::new(r#"{"mode":"global"}"#, true, false);
    let coordinator = coordinator();
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 272000, 256, false);
    let answer: Arc<ChatAnswer> = Arc::new(move |messages, cancel, progress| {
        agent.answer(
            messages,
            cancel,
            AnswerCallbacks {
                progress,
                preview: None,
            },
            "fixture",
        )
    });
    let snapshot = MeetingContextSnapshot {
        meeting_id: source.meeting_id.clone(),
        through_entry: source.through_entry,
        content: source.overview(),
    };
    let sent = coordinator
        .send(
            ChatRequest {
                directory: store.directory(),
                question: "总结",
                snapshot: &snapshot,
                reference: None,
                context_tokens: 272000,
                answer: Some(answer),
            },
            client.clone(),
        )
        .unwrap();
    client.wait_entered();
    assert!(
        coordinator
            .cancel(&source.meeting_id, Some(&sent.request_id))
            .unwrap()
    );
    client.release();
    client.wait_returned();
    assert_eq!(client.calls.lock().unwrap().len(), 1);
    assert_eq!(status(&coordinator, &store), "cancelled");
    coordinator
        .forget(&source.meeting_id, store.directory())
        .unwrap();
}

#[test]
fn chat_schema_and_begin_transaction_match_python_contract() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "数据库").unwrap();
    let history = ChatHistory::open(store.directory()).unwrap();
    let db = rusqlite::Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
    let ddl = |name: &str| {
        db.query_row("SELECT sql FROM sqlite_master WHERE name=?", [name], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    assert_eq!(
        ddl("chat_message"),
        "CREATE TABLE chat_message(\n                id INTEGER PRIMARY KEY, request_id TEXT, role TEXT, text TEXT,\n                status TEXT, error TEXT, model TEXT, created_at TEXT, through_entry INTEGER,\n                UNIQUE(request_id, role))"
    );
    assert_eq!(
        ddl("chat_context"),
        "CREATE TABLE chat_context(\n                id INTEGER PRIMARY KEY CHECK(id=1), summary TEXT NOT NULL DEFAULT '',\n                through_message INTEGER NOT NULL DEFAULT 0, model TEXT NOT NULL DEFAULT '',\n                updated_at TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'idle',\n                request_id TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT '',\n                revision INTEGER NOT NULL DEFAULT 0)"
    );
    db.execute("INSERT INTO chat_message(request_id,role,text,status,error,model,created_at,through_entry) VALUES('r','assistant','','pending','','fixture','',0)",[]).unwrap();
    assert!(history.begin("r", "问题", "fixture", 0).is_err());
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM chat_message WHERE role='user'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    history.recover().unwrap();
    assert_eq!(history.messages().unwrap()[0].status, "interrupted");
}

#[test]
fn independent_coordinator_does_not_recover_active_or_read_foreign_history() {
    let dir = common::TestDir::new();
    let a = MeetingStore::create(dir.path(), "甲").unwrap();
    let b = MeetingStore::create(dir.path(), "乙").unwrap();
    let first = coordinator();
    let second = coordinator();
    let blocked = Client::new("回答", true, false);
    let id = a.metadata().unwrap().id;
    let snap = a.context_snapshot().unwrap();
    assert!(send(&second, &b, &snap, "错误", blocked.clone(), 272000).is_err());
    assert!(second.snapshot(b.directory(), &id).is_err());
    assert!(second.reset_context(b.directory(), &id).is_err());
    assert!(
        second
            .compress(b.directory(), &id, blocked.clone(), 272000)
            .is_err()
    );
    assert!(
        second
            .send(
                ChatRequest {
                    directory: a.directory(),
                    snapshot: &snap,
                    question: "错误",
                    reference: Some(b.reference_snapshot().unwrap()),
                    context_tokens: 272000,
                    answer: None
                },
                blocked.clone()
            )
            .is_err()
    );
    assert!(blocked.calls.lock().unwrap().is_empty());
    ask(&first, &a, "问题", blocked.clone()).unwrap();
    blocked.wait_entered();
    assert_eq!(second.list(a.directory()).unwrap()[1].status, "pending");
    assert!(ask(&second, &a, "抢占", blocked.clone()).is_err());
    blocked.release();
    wait(|| second.list(a.directory()).unwrap()[1].status == "completed");
    assert!(second.list(b.directory()).unwrap().is_empty());
    first.close().unwrap();
    second.close().unwrap();
}
