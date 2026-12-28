use lc_meetings::chat::{ChatClient, ChatMessage, ChatMessageInput, build_chat_messages};
use lc_meetings::chat_context::ChatContext;
use lc_meetings::client::response_diagnostic;
use lc_meetings::meeting_agent::{AnswerCallbacks, MeetingAgent};
use lc_meetings::meeting_reference::MeetingReference;
use lc_meetings::{MeetingStore, Result, TranscriptEntry};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, atomic::AtomicBool};

mod common;

#[derive(Default)]
struct Client {
    calls: Mutex<Vec<Vec<ChatMessageInput>>>,
}

impl ChatClient for Client {
    fn model(&self) -> &str {
        "fixture"
    }
    fn chat(&self, messages: &[ChatMessageInput]) -> Result<String> {
        self.calls.lock().unwrap().push(messages.to_vec());
        Ok(r#"{"text":"确认。","citations":[0]}"#.into())
    }
}

fn capture(
    source: Arc<MeetingReference>,
    question: &str,
    history: &[ChatMessage],
    memory: Option<&ChatContext>,
) -> Vec<ChatMessageInput> {
    let client = Arc::new(Client::default());
    let original = build_chat_messages(&source.overview(), history, question, memory);
    let agent = MeetingAgent::new(source, Some(client.clone()), 272000, 256, true);
    agent
        .answer(
            &original,
            &AtomicBool::new(false),
            AnswerCallbacks {
                progress: &mut |_| {},
                preview: None,
            },
            "fixture",
        )
        .unwrap();
    client.calls.lock().unwrap().remove(0)
}

fn entry(id: i64, key: &str, start_seconds: f64, end_seconds: f64, text: &str) -> TranscriptEntry {
    TranscriptEntry {
        id,
        source_key: key.into(),
        start_seconds,
        end_seconds,
        text: text.into(),
    }
}

#[test]
fn test_questions_and_compression_memory_follow_the_entire_stable_source() {
    let source = Arc::new(MeetingReference::new(
        "m",
        "合成会议",
        &[entry(1, "a", 0., 20., &"原文内容。".repeat(500))],
    ));
    let first = capture(source.clone(), "何时发布？", &[], None);
    let memory = ChatContext {
        summary: "旧聊天摘要".into(),
        through_message: 0,
        model: String::new(),
        updated_at: String::new(),
        status: "completed".into(),
        request_id: String::new(),
        error: String::new(),
        revision: 1,
    };
    let other = capture(source, "谁负责？", &[], Some(&memory));
    let prefix = first[0].content.split_once("\n\n聊天与问题：\n").unwrap().0;
    assert!(other[0].content.starts_with(prefix));
    assert!(prefix.find("原文内容").unwrap() < first[0].content.find("何时发布").unwrap());
    assert!(!prefix.contains("旧聊天摘要") && other[0].content.contains("旧聊天摘要"));
    assert_eq!(first[0].content.matches("原文内容。").count(), 500);
    assert_eq!(first.len(), 1);
    assert_eq!(other.len(), 1);
}

#[test]
fn test_growing_meeting_keeps_old_source_before_changed_overview_and_chat() {
    let mut entries = vec![
        entry(1, "a", 0., 20., &"原始内容。".repeat(160)),
        entry(2, "b", 20., 30., "第二段"),
    ];
    let first = Arc::new(MeetingReference::new("m", "会议", &entries));
    entries.push(entry(3, "c", 30., 40., "新追加内容"));
    let grown = Arc::new(MeetingReference::new("m", "会议", &entries));
    let make = |id, role: &str, text: &str| ChatMessage {
        id,
        request_id: "r".into(),
        role: role.into(),
        text: text.into(),
        status: "completed".into(),
        model: "model".into(),
        error: String::new(),
        created_at: String::new(),
        through_entry: 2,
    };
    let history = vec![make(1, "user", "旧问题"), make(2, "assistant", "旧回答")];
    let before = capture(first, "问题甲", &[], None);
    let after = capture(grown, "问题乙", &history, None);
    let common: String = before[0]
        .content
        .chars()
        .zip(after[0].content.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a)
        .collect();
    assert!(common.contains("第二段") && !common.contains("新追加内容"));
    assert_eq!(
        after[1],
        ChatMessageInput {
            role: "assistant".into(),
            content: "旧回答".into()
        }
    );
    assert!(after.last().unwrap().content.starts_with("问题乙"));
    let payload: Value = serde_json::from_str(
        after
            .last()
            .unwrap()
            .content
            .rsplit_once("查阅任务（JSON）：\n")
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(payload, json!({"phase":"direct"}));
}

#[test]
fn test_cache_usage_adapters_do_not_treat_missing_statistics_as_a_cache_miss() {
    for usage in [
        json!({"input_tokens":9000,"input_tokens_details":{"cached_tokens":4864}}),
        json!({"prompt_tokens":9000,"prompt_tokens_details":{"cached_tokens":4864}}),
        json!({"prompt_tokens":9000,"prompt_cache_hit_tokens":4864}),
        json!({"input_tokens":9000,"cache_read_input_tokens":4864}),
    ] {
        let counters = response_diagnostic(&json!({"usage":usage}));
        assert_eq!(counters.input_tokens.unwrap().as_u64(), Some(9000));
        assert_eq!(counters.cached_tokens.unwrap().as_u64(), Some(4864));
    }
    assert!(response_diagnostic(&json!({})).cached_tokens.is_none());
    assert_eq!(
        response_diagnostic(&json!({"usage":{"input_tokens_details":{"cached_tokens":0}}}))
            .cached_tokens
            .unwrap()
            .as_u64(),
        Some(0)
    );
}

#[test]
fn test_direct_reference_uses_submit_time_snapshot() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "快照").unwrap();
    store.append("first", 0., 1., "首次确认").unwrap();
    let source = store.reference_snapshot().unwrap();
    store.append("later", 1., 2., "后来追加").unwrap();
    let calls = capture(source, "内容", &[], None);
    assert!(!calls.iter().any(|m| m.content.contains("后来追加")));
    assert!(calls[0].content.contains("首次确认"));
}
