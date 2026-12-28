#[path = "support/golden.rs"]
mod golden;

use lc_meetings::answer_preview::answer_preview;
use lc_meetings::chat::{ChatClient, ChatMessageInput, build_chat_messages};
use lc_meetings::chat_context::text_tokens;
use lc_meetings::meeting_agent::{AGENT_PROMPT, AnswerCallbacks, MeetingAgent};
use lc_meetings::meeting_reference::MeetingReference;
use lc_meetings::{MeetingError, Result, TranscriptEntry};
use lc_pycompat::{JsonOptions, json_dumps};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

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

struct Scripted {
    replies: Mutex<VecDeque<String>>,
    calls: Mutex<Vec<Vec<ChatMessageInput>>>,
}

impl Scripted {
    fn new(replies: Vec<Value>) -> Arc<Self> {
        Self::raw(replies.iter().map(dump).collect())
    }

    fn raw(replies: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn tasks(&self) -> Vec<Value> {
        self.calls.lock().unwrap().iter().map(|m| task(m)).collect()
    }
}

fn task(messages: &[ChatMessageInput]) -> Value {
    serde_json::from_str(
        messages
            .last()
            .unwrap()
            .content
            .rsplit_once("查阅任务（JSON）：\n")
            .unwrap()
            .1,
    )
    .unwrap()
}

impl ChatClient for Scripted {
    fn model(&self) -> &str {
        "fixture"
    }
    fn chat(&self, messages: &[ChatMessageInput]) -> Result<String> {
        self.calls.lock().unwrap().push(messages.to_vec());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| MeetingError::request_failed("script exhausted"))
    }
}

fn reference(count: usize) -> Arc<MeetingReference> {
    Arc::new(MeetingReference::new(
        "meeting",
        "讨论",
        &(0..count)
            .map(|i| TranscriptEntry {
                id: (i + 1) as i64,
                source_key: i.to_string(),
                start_seconds: (i * 60) as f64,
                end_seconds: (i * 60 + 20) as f64,
                text: format!("第{i}段，发布日期周五。"),
            })
            .collect::<Vec<_>>(),
    ))
}

fn run(source: &MeetingReference, agent: &MeetingAgent) -> Result<(String, Vec<String>)> {
    let mut progress = Vec::new();
    let result = agent.answer(
        &build_chat_messages(&source.overview(), &[], "何时发布？", None),
        &AtomicBool::new(false),
        AnswerCallbacks {
            progress: &mut |s| progress.push(s.to_owned()),
            preview: None,
        },
        "fixture",
    )?;
    Ok((result, progress))
}

#[test]
fn meeting_agent_matches_python_scripted_request_bytes() {
    let fixture = golden::load("lc-meetings", "meeting_agent.json");
    for c in fixture["cases"].as_array().unwrap() {
        let entries: Vec<TranscriptEntry> = serde_json::from_value(c["entries"].clone()).unwrap();
        let reference = Arc::new(MeetingReference::new(
            c["meeting_id"].as_str().unwrap(),
            c["title"].as_str().unwrap(),
            &entries,
        ));
        let steps = c["steps"].as_array().unwrap();
        let client = Scripted::raw(
            steps
                .iter()
                .map(|v| v["reply_json"].as_str().unwrap().to_owned())
                .collect(),
        );
        let messages: Vec<ChatMessageInput> =
            serde_json::from_value(c["messages"].clone()).unwrap();
        let agent = MeetingAgent::new(
            reference,
            Some(client.clone()),
            c["context_tokens"].as_u64().unwrap() as usize,
            c["max_calls"].as_u64().unwrap() as usize,
            c["full_context"].as_bool().unwrap(),
        );
        assert_eq!(
            AGENT_PROMPT.as_bytes(),
            c["system_prompt"].as_str().unwrap().as_bytes()
        );
        let usage = agent.input_usage(&messages);
        assert_eq!(
            usage.estimated_tokens,
            c["usage"]["estimated_tokens"].as_u64().unwrap() as usize
        );
        assert_eq!(
            usage.retrieval_mode,
            c["usage"]["retrieval_mode"].as_bool().unwrap()
        );
        assert_eq!(
            usage.tool_tokens,
            c["usage"]["tool_tokens"].as_u64().unwrap() as usize
        );
        let mut progress = Vec::new();
        let result = agent
            .answer(
                &messages,
                &AtomicBool::new(false),
                AnswerCallbacks {
                    progress: &mut |s| progress.push(s.to_owned()),
                    preview: None,
                },
                "fixture",
            )
            .unwrap();
        assert_eq!(result.as_bytes(), c["result"].as_str().unwrap().as_bytes());
        assert_eq!(json!(progress), c["progress"]);
        let calls = client.calls.lock().unwrap();
        assert_eq!(calls.len(), steps.len());
        for (call, step) in calls.iter().zip(steps) {
            assert_eq!(
                dump(&json!(call)).as_bytes(),
                step["messages_json"].as_str().unwrap().as_bytes(),
                "{}",
                c["id"]
            );
        }
    }
}

#[test]
fn test_targeted_search_reread_and_verify_only_send_retrieved_text() {
    let source = reference(80);
    let client = Scripted::new(vec![
        json!({"mode":"targeted"}),
        json!({"action":"search","terms":["发布日期"],"notes":"寻找日期"}),
        json!({"action":"read","cursor":70,"notes":"确认后续更新"}),
        json!({"action":"read","cursor":71,"notes":"已读70，继续核对71"}),
        json!({"action":"answer","text":"周五发布。","citations":[71]}),
        json!({"text":"最终确定周五发布。","citations":[71]}),
    ]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 256, false);
    let (result, events) = run(&source, &agent).unwrap();
    assert!(result.ends_with("来源：[01:11:00–01:11:20]"));
    let tasks = client.tasks();
    assert_eq!(tasks.last().unwrap()["phase"], "verify");
    assert!(!dump(&tasks[4]["tool_result"]).contains("第70段"));
    assert!(dump(&tasks[4]["tool_result"]).contains("第71段"));
    assert!(!dump(&json!(tasks)).contains("第79段"));
    assert!(events.contains(&"正在搜索会议原文…".into()));
    for m in client.calls.lock().unwrap().iter() {
        assert!(
            text_tokens(AGENT_PROMPT)
                + m.iter()
                    .map(|m| text_tokens(&m.content) + 12)
                    .sum::<usize>()
                + 4096
                <= 8192
        );
    }
}

#[test]
fn test_global_scan_covers_every_chunk_and_rechecks_citations() {
    let source = reference(9);
    let mut replies = vec![json!({"mode":"global"})];
    replies.extend((0..9).map(|i| json!({"findings":[{"text":"发布时间确认","citations":[i]}]})));
    replies.extend([
        json!({"text":"各时段均确认周五。","citations":[0,8]}),
        json!({"text":"各时段均确认周五。","citations":[0,8]}),
    ]);
    let client = Scripted::new(replies);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 256, false);
    let (result, progress) = run(&source, &agent).unwrap();
    let tasks = client.tasks();
    assert_eq!(
        tasks
            .iter()
            .filter(|p| p["phase"] == "extract")
            .map(|p| p["source"]["items"][0]["id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        (0..9).collect::<Vec<_>>()
    );
    assert_eq!(
        tasks.iter().find(|p| p["phase"] == "final").unwrap()["coverage"],
        json!({"read":9,"total":9})
    );
    assert!(progress.iter().any(|p| p.contains("9/9")));
    assert!(result.contains("[00:08:00–00:08:20]"));
}

#[test]
fn test_scan_never_silently_skips_batches_at_call_limit() {
    let source = reference(3);
    let client = Scripted::new(vec![json!({"mode":"global"}), json!({"findings":[]})]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 2, false);
    assert!(
        run(&source, &agent)
            .unwrap_err()
            .message
            .contains("请求上限")
    );
    assert!(!client.tasks().iter().any(|p| p["phase"] == "final"));
}

#[test]
fn test_unread_or_invalid_citations_never_become_an_answer() {
    let source = reference(3);
    for reply in [
        json!({"action":"answer","text":"编造","citations":[999]}),
        json!({"action":"answer","text":"没读原文","citations":[]}),
    ] {
        let agent = MeetingAgent::new(
            source.clone(),
            Some(Scripted::new(vec![json!({"mode":"targeted"}), reply])),
            8192,
            256,
            false,
        );
        assert_eq!(run(&source, &agent).unwrap_err().code, "agent_error");
    }
}

#[test]
fn test_bad_tool_arguments_recover_and_unknown_actions_cannot_execute() {
    let source = reference(3);
    let client = Scripted::new(vec![
        json!({"mode":"targeted"}),
        json!({"action":"shell","command":"anything"}),
        json!({"action":"read","cursor":"../file"}),
        json!({"action":"read","cursor":-1}),
        json!({"action":"read","cursor":true}),
        json!({"action":"search","terms":"发布日期"}),
        json!({"action":"search","terms":vec!["日期"; 9]}),
        json!({"action":"read","cursor":0}),
        json!({"action":"answer","text":"已核对","citations":[0]}),
        json!({"text":"已核对","citations":[0]}),
    ]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 256, false);
    assert!(run(&source, &agent).unwrap().0.contains("已核对"));
    let tasks = client.tasks();
    assert_eq!(
        tasks[2]["tool_result"],
        json!({"error":"未知指令，请使用 directory/search/read/scan/answer"})
    );
    for task in &tasks[3..8] {
        assert_eq!(
            task["tool_result"],
            json!({"error":"工具参数无效，请使用目录中的片段编号或有效关键词"})
        );
    }
    assert_eq!(tasks[8]["tool_result"]["items"][0]["id"], 0);
    assert_eq!(tasks[9]["phase"], "verify");
}

#[test]
fn test_answer_preview_decodes_only_the_top_level_body() {
    let fixture = golden::load("lc-meetings", "answer_preview.json");
    for c in fixture["cases"].as_array().unwrap() {
        let mut raw = String::new();
        for step in c["steps"].as_array().unwrap() {
            raw.push_str(step["delta"].as_str().unwrap());
            assert_eq!(
                answer_preview(&raw, c["require_action"].as_bool().unwrap()).as_bytes(),
                step["preview"].as_str().unwrap().as_bytes(),
                "{}",
                c["id"]
            );
        }
    }
    assert_eq!(
        answer_preview(
            r#"{"notes":"暂存资料","text":"公式 $\\alpha$\n\u4e2d"#,
            false
        ),
        "公式 $\\alpha$\n中"
    );
    assert_eq!(answer_preview(r#"{"text":"周五\uD83D"#, false), "周五");
    assert_eq!(
        answer_preview(r#"{"text":"周五\uD83D\uDE00"#, false),
        "周五😀"
    );
    assert_eq!(
        answer_preview(r#"{"findings":[{"text":"中间资料"}]}"#, false),
        ""
    );
    assert_eq!(
        answer_preview(r#"{"action":"read","text":"中间资料"#, true),
        ""
    );
    assert_eq!(
        answer_preview(r#"{"text":"校对中","action":"answer""#, true),
        "校对中"
    );
}

#[test]
fn test_short_meeting_uses_one_request_with_entire_source_and_history() {
    let source = reference(9);
    let client = Scripted::new(vec![json!({"text":"确定周五发布。","citations":[0,8]})]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 272000, 256, true);
    let messages:Vec<ChatMessageInput>=serde_json::from_value(json!([{"role":"user","content":"之前的问题"},{"role":"assistant","content":"之前的答复"},{"role":"user","content":"整场会议的决定"}])).unwrap();
    let result = agent
        .answer(
            &messages,
            &AtomicBool::new(false),
            AnswerCallbacks {
                progress: &mut |_| {},
                preview: None,
            },
            "fixture",
        )
        .unwrap();
    let calls = client.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(task(&calls[0])["phase"], "direct");
    let original: Value = serde_json::from_str(
        calls[0][0]
            .content
            .split_once("会议完整原文（JSON）：\n")
            .unwrap()
            .1
            .split_once("\n\n聊天与问题：\n")
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(original["source"], json!(source.chunks));
    assert!(calls[0][0].content.ends_with(&messages[0].content));
    assert_eq!(calls[0][1], messages[1]);
    assert!(result.contains("[00:08:00–00:08:20]"));
    let usage = agent.input_usage(&messages);
    assert!(!usage.retrieval_mode);
    assert_eq!(usage.tool_tokens, 0);
}

#[test]
fn test_direct_selection_counts_history_and_preserves_long_meeting_retrieval() {
    let source = reference(8);
    let agent = MeetingAgent::new(source.clone(), None, 8192, 256, true);
    let message = |text: String| {
        vec![ChatMessageInput {
            role: "user".into(),
            content: text,
        }]
    };
    assert!(agent.can_answer_directly(&message("问题".into())));
    assert!(!agent.can_answer_directly(&message("历史".repeat(5000))));
    let limited = MeetingAgent::new(source, None, 272000, 256, false);
    assert!(!limited.can_answer_directly(&message("问题".into())));
}

#[test]
fn test_full_context_has_no_short_meeting_threshold() {
    let source = Arc::new(MeetingReference::new(
        "m",
        "长会议",
        &[TranscriptEntry {
            id: 1,
            source_key: "a".into(),
            start_seconds: 0.,
            end_seconds: 7200.,
            text: "完整会议原文。".repeat(6000),
        }],
    ));
    assert!(source.source_tokens > 32768);
    for capacity in [256000, 1000000] {
        let agent = MeetingAgent::new(source.clone(), None, capacity, 256, true);
        let usage = agent.input_usage(&[ChatMessageInput {
            role: "user".into(),
            content: "整场决策".into(),
        }]);
        assert!(!usage.retrieval_mode);
        assert!(usage.estimated_tokens + 4096 < capacity);
    }
}

#[test]
fn test_direct_answer_rejects_invented_source() {
    let source = reference(3);
    let agent = MeetingAgent::new(
        source.clone(),
        Some(Scripted::new(vec![
            json!({"text":"编造","citations":[999]}),
        ])),
        272000,
        256,
        true,
    );
    assert!(run(&source, &agent).unwrap_err().message.contains("来源"));
}

#[test]
fn cancellation_stops_next_call() {
    struct Cancelling(Arc<AtomicBool>);
    impl ChatClient for Cancelling {
        fn model(&self) -> &str {
            "fixture"
        }
        fn chat(&self, _: &[ChatMessageInput]) -> Result<String> {
            self.0.store(true, Ordering::Release);
            Ok(r#"{"mode":"global"}"#.into())
        }
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let source = reference(3);
    let agent = MeetingAgent::new(
        source.clone(),
        Some(Arc::new(Cancelling(cancel.clone()))),
        8192,
        256,
        false,
    );
    let e = agent
        .answer(
            &build_chat_messages(&source.overview(), &[], "总结", None),
            &cancel,
            AnswerCallbacks {
                progress: &mut |_| {},
                preview: None,
            },
            "fixture",
        )
        .unwrap_err();
    assert_eq!(e.code, "cancelled");
}

#[test]
fn budget_errors_reject_unchecked_source_and_oversized_notes() {
    let source = reference(3);
    let client = Scripted::new(vec![json!({"mode":"targeted"})]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 4096, 256, false);
    let error = run(&source, &agent).unwrap_err();
    assert!(error.message.contains("查阅材料超过当前容量"));
    assert!(client.tasks().is_empty());

    let client = Scripted::new(vec![
        json!({"mode":"targeted"}),
        json!({"action":"read","cursor":0,"notes":"长".repeat(601)}),
    ]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 256, false);
    assert!(
        run(&source, &agent)
            .unwrap_err()
            .message
            .contains("查阅笔记过长")
    );
    assert_eq!(client.tasks().len(), 2);

    let client = Scripted::new(vec![
        json!({"mode":"global"}),
        json!({"findings":[{"text":"长".repeat(1400),"citations":[0]}]}),
    ]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 256, false);
    assert!(
        run(&source, &agent)
            .unwrap_err()
            .message
            .contains("整场提取的事实超过当前回答预算")
    );
    assert!(!client.tasks().iter().any(|p| p["phase"] == "final"));
}

#[test]
fn empty_reference_returns_local_answer_without_request() {
    let source = reference(0);
    let client = Scripted::new(vec![]);
    let agent = MeetingAgent::new(source.clone(), Some(client.clone()), 8192, 256, true);
    assert_eq!(
        run(&source, &agent).unwrap().0,
        "当前会议还没有已确认的转写内容。"
    );
    assert!(client.tasks().is_empty());
}
