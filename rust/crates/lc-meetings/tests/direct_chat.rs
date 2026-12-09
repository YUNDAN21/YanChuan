#![cfg(windows)]

mod common;
use lc_meetings::chat::{
    CHAT_SYSTEM_PROMPT, ChatClient, ChatCoordinator, ChatHistory, ChatMessageInput,
    build_chat_messages,
};
use lc_meetings::chat_context::COMPACTION_PROMPT;
use lc_meetings::client::{HttpSummaryClient, SummarySettings};
use lc_meetings::http_transport::WinHttpClient;
use lc_meetings::meeting_agent::{AGENT_PROMPT, AnswerCallbacks, MeetingAgent};
use lc_meetings::meeting_reference::MeetingReference;
use lc_meetings::{MeetingStore, TranscriptEntry};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Once, atomic::AtomicBool};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(5);
const PROTOCOLS: [&str; 3] = ["chat_completions", "responses", "anthropic"];

fn no_dialogs() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };
    static MODE: Once = Once::new();
    MODE.call_once(|| {
        // SAFETY: These documented flags disable critical error and crash dialogs.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        }
    });
}

fn completed(protocol: &str, text: &str) -> Value {
    match protocol {
        "chat_completions" => {
            json!({"choices":[{"finish_reason":"stop","message":{"content":text}}]})
        }
        "responses" => {
            json!({"status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":text}]}]})
        }
        "anthropic" => {
            json!({"type":"message","stop_reason":"end_turn","content":[{"type":"text","text":text}]})
        }
        _ => unreachable!(),
    }
}

fn request(stream: &mut TcpStream) -> Value {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("POST "));
    let mut length = None;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut bytes = vec![0; length.unwrap()];
    reader.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn server(protocol: &str, replies: Vec<String>) -> (String, JoinHandle<Vec<Value>>) {
    no_dialogs();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let protocol = protocol.to_owned();
    let handle = thread::spawn(move || {
        let mut bodies = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + WAIT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing loopback request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("loopback accept: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(WAIT)).unwrap();
            stream.set_write_timeout(Some(WAIT)).unwrap();
            bodies.push(request(&mut stream));
            let payload = serde_json::to_vec(&completed(&protocol, &reply)).unwrap();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",payload.len()).unwrap();
            stream.write_all(&payload).unwrap();
        }
        bodies
    });
    (base, handle)
}

fn client(base_url: String, protocol: &str, prompt: &str) -> Arc<HttpSummaryClient> {
    Arc::new(
        HttpSummaryClient::new(
            SummarySettings {
                base_url,
                model: "chat-model".into(),
                api_key: "sk-test-fake-01".into(),
                timeout: WAIT,
                system_prompt: prompt.into(),
                protocol: protocol.into(),
                reasoning_effort: "default".into(),
            },
            Arc::new(WinHttpClient),
        )
        .unwrap(),
    )
}

fn turns<'a>(protocol: &str, body: &'a Value) -> &'a [Value] {
    if protocol == "responses" {
        body["input"].as_array().unwrap()
    } else {
        body["messages"].as_array().unwrap()
    }
}

fn prompt<'a>(protocol: &str, body: &'a Value) -> &'a str {
    match protocol {
        "responses" => body["instructions"].as_str().unwrap(),
        "anthropic" => body["system"].as_str().unwrap(),
        _ => body["messages"][0]["content"].as_str().unwrap(),
    }
}

fn task(protocol: &str, body: &Value) -> Value {
    let last = turns(protocol, body).last().unwrap()["content"]
        .as_str()
        .unwrap();
    serde_json::from_str(last.rsplit_once("查阅任务（JSON）：\n").unwrap().1).unwrap()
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

fn run(reference: &MeetingReference, agent: &MeetingAgent) -> lc_meetings::Result<String> {
    agent.answer(
        &build_chat_messages(&reference.overview(), &[], "何时发布？", None),
        &AtomicBool::new(false),
        AnswerCallbacks {
            progress: &mut |_| {},
            preview: None,
        },
        "fixture",
    )
}

#[test]
fn test_multiturn_real_http_all_protocols() {
    let messages:Vec<ChatMessageInput>=serde_json::from_value(json!([
        {"role":"user","content":"会议原文"},{"role":"assistant","content":"首次回答"},{"role":"user","content":"追问"}])).unwrap();
    for protocol in PROTOCOLS {
        let (base, server) = server(protocol, vec!["再次回答".into()]);
        let result = client(base, protocol, CHAT_SYSTEM_PROMPT)
            .chat(&messages)
            .unwrap();
        assert_eq!(result, "再次回答");
        let bodies = server.join().unwrap();
        let turns = turns(protocol, &bodies[0]);
        assert_eq!(json!(turns[turns.len() - 3..]), json!(messages));
        if protocol == "responses" {
            assert_eq!(bodies[0]["store"], false);
        }
    }
}

#[test]
fn test_compression_uses_dedicated_prompt_for_all_protocols() {
    for protocol in PROTOCOLS {
        let dir = common::TestDir::new();
        let store = MeetingStore::create(dir.path(), "协议").unwrap();
        let history = ChatHistory::open(store.directory()).unwrap();
        for i in 0..3 {
            let id = i.to_string();
            history
                .begin(&id, &"用户需求".repeat(40), "fixture", 0)
                .unwrap();
            history
                .finish(&id, "completed", &"原始讨论细节".repeat(40), "")
                .unwrap();
        }
        history.close().unwrap();
        let (base, server) = server(protocol, vec!["保留关键结论。".into()]);
        let coordinator = ChatCoordinator::new(None, Duration::from_secs(180)).unwrap();
        coordinator
            .compress(
                store.directory(),
                &store.metadata().unwrap().id,
                client(base, protocol, COMPACTION_PROMPT),
                272000,
            )
            .unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            let status = coordinator.context(store.directory()).unwrap().status;
            if status != "compressing" {
                assert_eq!(status, "completed");
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let bodies = server.join().unwrap();
        assert_eq!(bodies[0]["model"], "chat-model");
        assert_eq!(prompt(protocol, &bodies[0]), COMPACTION_PROMPT);
        assert!(!bodies[0].to_string().contains("meeting_reference"));
        coordinator.close().unwrap();
    }
}

#[test]
fn test_direct_meeting_http_roundtrip_has_one_request() {
    for protocol in PROTOCOLS {
        let (base, server) = server(
            protocol,
            vec![r#"{"text":"周五验收。","citations":[0]}"#.into()],
        );
        let reference = reference(3);
        let agent = MeetingAgent::new(
            reference.clone(),
            Some(client(base, protocol, AGENT_PROMPT)),
            272000,
            256,
            true,
        );
        assert!(run(&reference, &agent).unwrap().starts_with("周五验收"));
        let bodies = server.join().unwrap();
        assert_eq!(bodies.len(), 1);
        let body = &bodies[0];
        assert_eq!(task(protocol, body)["phase"], "direct");
        let user = turns(protocol, body)
            .iter()
            .find(|t| t["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        let source: Value = serde_json::from_str(
            user.split_once("会议完整原文（JSON）：\n")
                .unwrap()
                .1
                .split_once("\n\n聊天与问题：\n")
                .unwrap()
                .0,
        )
        .unwrap();
        assert_eq!(source["source"].as_array().unwrap().len(), 3);
    }
}

#[test]
fn test_portable_action_contract_over_real_http() {
    for protocol in PROTOCOLS {
        let (base, server) = server(protocol, vec![r#"{"mode":"global"}"#.into()]);
        let source = reference(1);
        let agent = MeetingAgent::new(
            source.clone(),
            Some(client(base, protocol, AGENT_PROMPT)),
            272000,
            1,
            false,
        );
        assert!(
            run(&source, &agent)
                .unwrap_err()
                .message
                .contains("请求上限")
        );
        let body = &server.join().unwrap()[0];
        assert_eq!(prompt(protocol, body), AGENT_PROMPT);
        assert_eq!(task(protocol, body)["phase"], "route");
    }
}

#[test]
fn test_complete_agent_wire_loop_for_all_protocols() {
    for protocol in PROTOCOLS {
        for mode in ["targeted", "global"] {
            let mut replies = vec![json!({"mode":mode})];
            let answer = json!({"text":"周五发布。","citations":[0]});
            let phases = if mode == "global" {
                replies.extend([
                    json!({"findings":[{"text":"周五发布。","citations":[0]}]}),
                    answer.clone(),
                    answer,
                ]);
                ["route", "extract", "final", "verify"]
            } else {
                replies.extend([
                    json!({"action":"read","cursor":0}),
                    json!({"action":"answer","text":"周五发布。","citations":[0]}),
                    answer,
                ]);
                ["route", "research", "research", "verify"]
            };
            let (base, server) = server(protocol, replies.iter().map(Value::to_string).collect());
            let source = reference(2);
            let agent = MeetingAgent::new(
                source.clone(),
                Some(client(base, protocol, AGENT_PROMPT)),
                272000,
                256,
                false,
            );
            let text = run(&source, &agent).unwrap();
            assert!(text.starts_with("周五发布") && text.contains("来源：[00:00:00"));
            let bodies = server.join().unwrap();
            let tasks: Vec<_> = bodies.iter().map(|b| task(protocol, b)).collect();
            assert_eq!(
                tasks
                    .iter()
                    .map(|p| p["phase"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                phases
            );
        }
    }
}
