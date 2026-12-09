#![cfg(windows)]

mod common;
#[path = "support/golden.rs"]
mod golden;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lc_meetings::chat::{ChatClient, ChatMessageInput};
use lc_meetings::client::{HttpSummaryClient, SummarySettings, response_diagnostic};
use lc_meetings::http_transport::{API_RESPONSE_LIMIT, Headers, USER_AGENT, WinHttpClient};
use lc_meetings::prompts::SUMMARY_SYSTEM_PROMPT;
use lc_meetings::worker::{SummaryClient, SummaryUpdate, SummaryWorker, SummaryWorkerOptions};
use lc_meetings::{MeetingStore, TranscriptEntry};
use serde_json::{Value, json};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const WAIT: Duration = Duration::from_secs(4);
const KEY: &str = "sk-test-fake-01";
const PRIVATE_REPLY: &str = "fixture-provider-private-content";
const PRIVATE_INPUT: &str = "fixture-private-meeting-input";
const HTTP_FAILURE: &str = "AI 服务连接失败或超时，请重试或切换模型。";

fn no_dialogs() {
    static ERROR_MODE: Once = Once::new();
    ERROR_MODE.call_once(|| {
        // SAFETY: These documented flags disable critical-error and crash dialogs.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        }
    });
}

fn loopback<T: Send + 'static>(
    serve: impl FnOnce(TcpStream) -> T + Send + 'static,
) -> (String, JoinHandle<T>) {
    no_dialogs();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "loopback request missing");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept fixture request: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        serve(stream)
    });
    (base, server)
}

struct Request {
    target: String,
    headers: Headers,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let mut start = line.split_whitespace();
    assert_eq!(start.next(), Some("POST"));
    let target = start.next().unwrap().to_owned();
    let mut headers = Vec::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.push((name.into(), value.trim().into()));
    }
    let mut request = Request {
        target,
        headers,
        body: Vec::new(),
    };
    let length = request.header("Content-Length").unwrap().parse().unwrap();
    request.body.resize(length, 0);
    reader.read_exact(&mut request.body).unwrap();
    request
}

fn reply_headers(stream: &mut TcpStream, status: u16, len: usize, extra: &str) {
    write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {len}\r\nConnection: close\r\n{extra}\r\n"
    )
    .unwrap();
}

fn reply(status: u16, body: Vec<u8>) -> (String, JoinHandle<Request>) {
    loopback(move |mut stream| {
        let request = read_request(&mut stream);
        reply_headers(
            &mut stream,
            status,
            body.len(),
            "Content-Type: application/json\r\n",
        );
        let _ = stream.write_all(&body);
        request
    })
}

fn settings(url: String, protocol: &str) -> SummarySettings {
    SummarySettings {
        base_url: url,
        model: "requested-model".into(),
        system_prompt: SUMMARY_SYSTEM_PROMPT.into(),
        protocol: protocol.into(),
        reasoning_effort: "default".into(),
        api_key: KEY.into(),
        timeout: WAIT,
    }
}

fn client(url: String, protocol: &str) -> HttpSummaryClient {
    HttpSummaryClient::new(settings(url, protocol), Arc::new(WinHttpClient)).unwrap()
}

fn completed(protocol: &str, text: &str) -> Value {
    match protocol {
        "chat_completions" => {
            json!({"choices": [{"finish_reason":"stop","message":{"content":text}}]})
        }
        "responses" => json!({"status":"completed","output":[
            {"type":"reasoning","summary":[{"type":"summary_text","text":PRIVATE_REPLY}]},
            {"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":text}]}
        ]}),
        "anthropic" => json!({"type":"message","stop_reason":"end_turn","content":[
            {"type":"thinking","thinking":PRIVATE_REPLY},{"type":"text","text":text}
        ]}),
        _ => unreachable!(),
    }
}

fn assert_safe(value: &str) {
    assert!(
        ![KEY, PRIVATE_REPLY, PRIVATE_INPUT]
            .iter()
            .any(|secret| value.contains(secret)),
        "diagnostic leaked fixture data"
    );
}

#[test]
fn test_real_http_wire_auth_input_and_output_for_each_protocol() {
    let input = TranscriptEntry {
        id: 1,
        source_key: "a".into(),
        start_seconds: 3.0,
        end_seconds: 8.0,
        text: "周五交付。".into(),
    };
    for (protocol, endpoint) in [
        ("chat_completions", "/chat/completions"),
        ("responses", "/responses"),
        ("anthropic", "/messages"),
    ] {
        for complete_url in [false, true] {
            let payload = completed(
                protocol,
                &format!("\u{1f}第一条&#X00020;结论。 &nBsP;{KEY} &lt; x &amp; y&#00032;"),
            );
            let (base, server) = reply(200, serde_json::to_vec(&payload).unwrap());
            let url = format!(
                "{base}/gateway/v1{}",
                if complete_url { endpoint } else { "" }
            );
            let mut config = settings(url, protocol);
            if complete_url {
                config.system_prompt = "只总结核心结论。".into();
            }
            let system_prompt = config.system_prompt.clone();
            let client = HttpSummaryClient::new(config, Arc::new(WinHttpClient)).unwrap();
            let text = client
                .summarize("周会", std::slice::from_ref(&input), "此前确认了范围。")
                .unwrap();
            assert_safe(&text);
            assert_eq!(text, "第一条 结论。  [redacted] &lt; x &amp; y");
            let request = server.join().unwrap();
            assert_eq!(request.target, format!("/gateway/v1{endpoint}"));
            assert_eq!(request.header("User-Agent"), Some(USER_AGENT));
            assert_eq!(request.header("Accept"), Some("application/json"));
            assert_eq!(request.header("Content-Type"), Some("application/json"));
            if protocol == "anthropic" {
                assert!(request.header("x-api-key") == Some(KEY));
                assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
                assert!(request.header("Authorization").is_none());
            } else {
                assert!(
                    request
                        .header("Authorization")
                        .is_some_and(|auth| auth.strip_prefix("Bearer ") == Some(KEY))
                );
                assert!(request.header("x-api-key").is_none());
            }
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["model"], "requested-model");
            assert_eq!(body["stream"], false);
            let content = if protocol == "responses" {
                assert_eq!(body["instructions"], system_prompt);
                assert_eq!(body["max_output_tokens"], 4096);
                assert_eq!(body["store"], false);
                assert!(body.get("messages").is_none());
                &body["input"][0]["content"][0]["text"]
            } else {
                assert_eq!(body["max_tokens"], 4096);
                assert_eq!(
                    body.get("system")
                        .unwrap_or(&body["messages"][0]["content"]),
                    &system_prompt
                );
                &body["messages"].as_array().unwrap().last().unwrap()["content"]
            };
            let summary: Value = serde_json::from_str(content.as_str().unwrap()).unwrap();
            assert_eq!(summary["previous_context"], "此前确认了范围。");
            assert_eq!(
                summary["new_transcript"][0],
                "[00:00:03–00:00:08] 周五交付。"
            );
        }
    }
}

#[test]
fn test_http_errors_malformed_json_and_redirects_do_not_expose_or_forward_keys() {
    let target = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    target.set_nonblocking(true).unwrap();
    let location = format!(
        "Location: http://{}/redirect?unused={KEY}\r\n",
        target.local_addr().unwrap()
    );
    for status in [302, 307] {
        let location = location.clone();
        let (base, server) = loopback(move |mut stream| {
            let _ = read_request(&mut stream);
            reply_headers(&mut stream, status, 0, &location);
        });
        let error = client(base, "responses")
            .generate(PRIVATE_INPUT)
            .unwrap_err();
        assert_safe(&error.message);
        assert_eq!(
            error.message,
            format!("AI 服务：服务请求失败（HTTP {status}）。")
        );
        server.join().unwrap();
        assert!(matches!(target.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
    }
    let (base, server) = reply(200, format!("invalid {KEY} {PRIVATE_REPLY}").into_bytes());
    let error = client(base, "chat_completions")
        .generate(PRIVATE_INPUT)
        .unwrap_err();
    assert_safe(&error.message);
    assert_eq!(error.message, "总结服务返回了无法解析的响应");
    server.join().unwrap();
}

#[test]
fn status_diagnostics_use_headers_and_disconnect_without_reading_body() {
    for (status, extra, detail) in [
        (401, "", "认证失败，请检查 API 密钥"),
        (403, "", "访问被拒绝，请检查 API 密钥权限及服务端访问规则"),
        (
            403,
            "Content-Type: Text/HTML; charset=utf-8\r\n",
            "请求被网关或防护页面拦截，请检查服务端访问规则",
        ),
        (
            403,
            "cf-mitigated: challenge\r\n",
            "请求被网关或防护页面拦截，请检查服务端访问规则",
        ),
        (500, "Content-Type: text/html\r\n", "服务请求失败"),
    ] {
        let (base, server) = loopback(move |mut stream| {
            let _ = read_request(&mut stream);
            reply_headers(&mut stream, status, 4096, extra);
            let _ = write!(stream, "<html>{KEY} {PRIVATE_REPLY}</html>");
            observes_disconnect(&mut stream);
        });
        let mut config = settings(base, "chat_completions");
        config.timeout = Duration::from_secs(1);
        let error = HttpSummaryClient::new(config, Arc::new(WinHttpClient))
            .unwrap()
            .generate(PRIVATE_INPUT)
            .unwrap_err();
        assert_safe(&error.message);
        assert_eq!(error.code, "summary_error");
        assert_eq!(
            error.message,
            format!("AI 服务：{detail}（HTTP {status}）。")
        );
        server.join().unwrap();
    }
}

fn observes_disconnect(stream: &mut TcpStream) {
    let result = stream.read(&mut [0]);
    assert!(matches!(result, Ok(0)) || result.is_err_and(|error| matches_disconnect(&error)));
}

fn matches_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
    )
}

#[test]
fn a_4_mib_response_succeeds_and_one_more_byte_is_rejected() {
    for extra in [0, 1] {
        let mut payload = serde_json::to_vec(&completed("chat_completions", "正文")).unwrap();
        payload.resize(API_RESPONSE_LIMIT + extra, b' ');
        let (base, server) = reply(200, payload);
        let result = client(base, "chat_completions").generate(PRIVATE_INPUT);
        if extra == 0 {
            assert_eq!(result.unwrap(), "正文");
        } else {
            let error = result.unwrap_err();
            assert_safe(&error.message);
            assert_eq!(error.message, "AI 服务响应超过大小限制，本次未更新进度。");
        }
        server.join().unwrap();
    }
}

#[test]
fn test_periodic_response_bytes_do_not_extend_request_forever() {
    let (base, server) = loopback(|mut stream| {
        let _ = read_request(&mut stream);
        reply_headers(&mut stream, 200, 4096, "Content-Type: application/json\r\n");
        for _ in 0..150 {
            if stream.write_all(b" ").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
    });
    let mut config = settings(base, "chat_completions");
    config.timeout = Duration::from_millis(350);
    let client = HttpSummaryClient::new(config, Arc::new(WinHttpClient)).unwrap();
    let started = Instant::now();
    let error = client.generate(PRIVATE_INPUT).unwrap_err();
    assert_eq!(error.message, HTTP_FAILURE);
    assert!(started.elapsed() < Duration::from_millis(1_200));
    server.join().unwrap();
}

#[test]
fn cancellation_before_send_does_not_connect() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = client(
        format!("http://{}", listener.local_addr().unwrap()),
        "responses",
    );
    let cancelled = AtomicBool::new(true);
    let error = client.chat_cancellable(&[], &cancelled).unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert!(matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
}

#[test]
fn cancellation_closes_upload_header_wait_and_body_read() {
    for phase in ["upload", "headers", "body"] {
        let (ready, entered) = mpsc::channel();
        let (unblock, proceed) = mpsc::channel();
        let (base, server) = loopback(move |mut stream| {
            if phase == "upload" {
                assert!(stream.peek(&mut [0; 1024]).unwrap() > 0);
            } else {
                let _ = read_request(&mut stream);
                if phase == "body" {
                    reply_headers(
                        &mut stream,
                        200,
                        32_768,
                        "Content-Type: application/json\r\n",
                    );
                    stream.write_all(b"{").unwrap();
                }
            }
            ready.send(()).unwrap();
            if phase == "upload" {
                // Leave the upload unread until the cancellation call returns.
                proceed.recv_timeout(WAIT).unwrap();
                let result = io::copy(&mut stream, &mut io::sink());
                assert!(result.is_ok() || result.is_err_and(|error| matches_disconnect(&error)));
            } else {
                observes_disconnect(&mut stream);
            }
        });
        let client = client(base, "chat_completions");
        let content = if phase == "upload" {
            "x".repeat(4 * 1024 * 1024 - 16 * 1024)
        } else {
            PRIVATE_INPUT.into()
        };
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let result = scope.spawn(|| {
                client.chat_cancellable(
                    &[ChatMessageInput {
                        role: "user".into(),
                        content,
                    }],
                    &cancel,
                )
            });
            entered.recv_timeout(WAIT).unwrap();
            let started = Instant::now();
            cancel.store(true, Ordering::Release);
            let error = result.join().unwrap().unwrap_err();
            assert_eq!(error.code, "cancelled");
            assert_safe(&error.message);
            assert!(started.elapsed() < Duration::from_secs(2), "{phase}");
        });
        if phase == "upload" {
            unblock.send(()).unwrap();
        }
        server.join().unwrap();
    }
}

#[test]
fn two_to_four_mib_post_body_reaches_the_server_intact() {
    for size in [2 * 1024 * 1024, 4 * 1024 * 1024 - 16 * 1024] {
        let (base, server) = reply(
            200,
            serde_json::to_vec(&completed("responses", "已收到")).unwrap(),
        );
        let client = client(base, "responses");
        let mut content = "开头👩‍💻\n".to_owned();
        content.push_str(&"x".repeat(size));
        content.push_str("\n末尾🫨");
        let messages = [ChatMessageInput {
            role: "user".into(),
            content,
        }];
        assert_eq!(client.chat(&messages).unwrap(), "已收到");
        let request = server.join().unwrap();
        assert!((2 * 1024 * 1024..=4 * 1024 * 1024).contains(&request.body.len()));
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert!(
            body["input"][0]["content"].as_str() == Some(&messages[0].content),
            "large request content differs"
        );
        assert_eq!(
            request
                .header("Content-Length")
                .unwrap()
                .parse::<usize>()
                .unwrap(),
            request.body.len()
        );
    }
}

#[test]
fn test_empty_responses_preserve_safe_numeric_diagnostics() {
    const CHILD: &str = "LC_F1_DIAGNOSTIC_CHILD";
    if std::env::var_os(CHILD).is_none() {
        no_dialogs();
        let output = Command::new(std::env::current_exe().unwrap())
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "--exact",
                "test_empty_responses_preserve_safe_numeric_diagnostics",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_safe(&stderr);
        assert_safe(&stdout);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        for diagnostic in [
            "output_tokens=4096",
            "reasoning_tokens=4096",
            "reasoning_tokens=0",
            "request started",
            "request ended",
            "messages=1 text_blocks=1 reasoning_items=1",
        ] {
            assert!(
                stderr.contains(diagnostic),
                "missing diagnostic: {diagnostic}"
            );
        }
        return;
    }
    for only_reasoning in [false, true] {
        let mut payload = completed("responses", "");
        payload["usage"] = json!({"output_tokens": 4096, "output_tokens_details": {
            "reasoning_tokens": if only_reasoning { 4096 } else { 0 }
        }});
        payload["provider_debug"] = json!(format!("{PRIVATE_REPLY} {KEY}"));
        let (base, server) = reply(200, serde_json::to_vec(&payload).unwrap());
        let error = client(base, "responses")
            .generate(PRIVATE_INPUT)
            .unwrap_err();
        assert_safe(&error.message);
        assert_eq!(
            error.message,
            if only_reasoning {
                "模型仅返回推理过程，没有生成正文；请降低思考强度或切换模型。"
            } else {
                "API 返回成功状态但正文为空，请重试或检查渠道的模型/协议配置。"
            }
        );
        server.join().unwrap();
    }
}

#[test]
fn response_diagnostic_handles_python_integer_counts_and_fallbacks() {
    let payload: Value = serde_json::from_str(
        r#"{"usage":{
      "completion_tokens":18446744073709551616, "completion_tokens_details":{"reasoning_tokens":2},
      "prompt_tokens":3, "prompt_tokens_details":{"cached_tokens":1}, "cache_read_input_tokens":9
    }, "output":[null, {"type":"reasoning"}, {"type":"message","content":{
      "type":"output_text"
    }}, {"type":"message","content":[{"type":"output_text"}, {"type":"refusal"}, 5]}]}"#,
    )
    .unwrap();
    let counts = response_diagnostic(&payload);
    assert_eq!(
        counts.output_tokens.unwrap().to_string(),
        "18446744073709551616"
    );
    assert_eq!(counts.reasoning_tokens.unwrap().as_u64(), Some(2));
    assert_eq!(counts.input_tokens.unwrap().as_u64(), Some(3));
    assert_eq!(counts.cached_tokens.unwrap().as_u64(), Some(1));
    assert_eq!(
        (counts.messages, counts.text_blocks, counts.reasoning_items),
        (2, 1, 1)
    );
    let counts = response_diagnostic(&json!({"usage": {
        "output_tokens": true, "completion_tokens": 2, "output_tokens_details": false,
        "completion_tokens_details": {"reasoning_tokens": 99},
        "input_tokens": 1.0, "input_tokens_details": {"cached_tokens": null}, "prompt_cache_hit_tokens": 7,
    }}));
    assert_eq!(
        (
            counts.output_tokens,
            counts.reasoning_tokens,
            counts.input_tokens,
            counts.cached_tokens
        ),
        (None, None, None, None)
    );
    let counts = response_diagnostic(&json!({"usage": {
        "prompt_tokens": -2, "prompt_tokens_details": "invalid", "cache_read_input_tokens": 0,
    }}));
    assert_eq!(counts.input_tokens, None);
    assert_eq!(counts.cached_tokens.unwrap().as_u64(), Some(0));
}

fn assert_worker_preserves_cursor(protocol: &str, status: u16, payload: Value) {
    let dir = common::TestDir::new();
    let store = Arc::new(MeetingStore::create(dir.path(), "保留记录").unwrap());
    let entry = store
        .append("a", 0.0, 3.0, "已有会议记录。")
        .unwrap()
        .unwrap();
    let (base, server) = reply(status, serde_json::to_vec(&payload).unwrap());
    let (updates, events) = mpsc::channel();
    let worker = SummaryWorker::new(
        store.clone(),
        Arc::new(client(base, protocol)),
        SummaryWorkerOptions {
            automatic: false,
            ..SummaryWorkerOptions::default()
        },
        Arc::new(move |event| updates.send(event).unwrap()),
    )
    .unwrap();
    worker.start().unwrap();
    worker.close(true);
    assert!(worker.wait(Some(WAIT)));
    assert!(!worker.running());
    assert!(!worker.is_pending());
    assert!(!worker.last_error().is_empty());
    assert_safe(&worker.last_error());
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    assert_eq!(store.entries(0, None).unwrap(), [entry]);
    assert!(store.summaries().unwrap().is_empty());
    let errors = store.summary_errors().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].message, worker.last_error());
    let events = events.try_iter().collect::<Vec<_>>();
    assert!(
        !events
            .iter()
            .any(|event| format!("{event:?}").contains(KEY))
    );
    assert_eq!(
        events,
        [
            SummaryUpdate::Busy(true),
            SummaryUpdate::Error(worker.last_error()),
            SummaryUpdate::Busy(false),
        ]
    );
    server.join().unwrap();
    store.close().unwrap();
}

#[test]
fn test_failed_or_truncated_responses_preserve_summary_checkpoint() {
    for (status, payload) in [
        (503, json!({"upstream": KEY})),
        (
            200,
            json!({"choices":[{"finish_reason":"length","message":{"content":"incomplete"}}]}),
        ),
        (200, completed("chat_completions", "")),
    ] {
        assert_worker_preserves_cursor("chat_completions", status, payload);
    }
}

#[test]
fn test_new_protocol_failures_preserve_entries_and_checkpoint() {
    for (protocol, payload) in [
        ("responses", json!({"status":"incomplete", "output":[]})),
        (
            "responses",
            json!({"status":"failed","error":{"message":KEY}}),
        ),
        ("responses", completed("responses", "")),
        (
            "responses",
            json!({"status":"completed","output":[{"type":"function_call"}]}),
        ),
        (
            "anthropic",
            json!({"type":"message","stop_reason":"max_tokens","content":[{"type":"text","text":"未完成"}]}),
        ),
        (
            "anthropic",
            json!({"type":"message","stop_reason":"tool_use","content":[]}),
        ),
        ("anthropic", completed("anthropic", "")),
        ("anthropic", json!({"type":"error","error":{"message":KEY}})),
    ] {
        assert_worker_preserves_cursor(protocol, 200, payload);
    }
}

#[test]
fn abandoning_summary_cancels_the_http_exchange_and_leaves_the_cursor_unchanged() {
    let dir = common::TestDir::new();
    let store = Arc::new(MeetingStore::create(dir.path(), "待总结会议").unwrap());
    store.append("a", 0.0, 2.0, PRIVATE_INPUT).unwrap();
    let (entered, requested) = mpsc::channel();
    let (base, server) = loopback(move |mut stream| {
        let _ = read_request(&mut stream);
        reply_headers(&mut stream, 200, 4096, "Content-Type: application/json\r\n");
        stream.write_all(b"{").unwrap();
        entered.send(()).unwrap();
        observes_disconnect(&mut stream);
    });
    let (updates, events) = mpsc::channel();
    let worker = SummaryWorker::new(
        store.clone(),
        Arc::new(client(base, "chat_completions")),
        SummaryWorkerOptions {
            automatic: false,
            ..SummaryWorkerOptions::default()
        },
        Arc::new(move |update| {
            let _ = updates.send(update);
        }),
    )
    .unwrap();
    worker.start().unwrap();
    assert!(worker.request().unwrap());
    requested.recv_timeout(WAIT).unwrap();
    worker.abandon();
    assert!(worker.wait(Some(Duration::from_secs(2))));
    server.join().unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    assert!(store.summaries().unwrap().is_empty());
    assert!(store.summary_errors().unwrap().is_empty());
    assert!(worker.last_error().is_empty());
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [SummaryUpdate::Busy(true), SummaryUpdate::Busy(false)]
    );
    store.close().unwrap();
}

#[test]
fn http_posts_match_python_golden_wire_bytes() {
    let fixture = golden::load("lc-meetings", "http_requests.json");
    let model = fixture["parameters"]["model"].as_str().unwrap();
    for protocol in ["chat_completions", "responses", "anthropic"] {
        for mode in ["summary", "chat-high", "compression-none"] {
            let case = golden::case(&fixture, &format!("{protocol}-{mode}"));
            let (base, server) = reply(
                200,
                serde_json::to_vec(&completed(protocol, "已收到")).unwrap(),
            );
            let mut settings = settings(format!("{base}/gateway/v1"), protocol);
            settings.model = model.into();
            settings.system_prompt = case["system_prompt"].as_str().unwrap().into();
            settings.reasoning_effort = case["reasoning_effort"].as_str().unwrap().into();
            let client = HttpSummaryClient::new(settings, Arc::new(WinHttpClient)).unwrap();
            let text = if mode == "summary" {
                client.generate(case["content"].as_str().unwrap()).unwrap()
            } else {
                let messages: Vec<ChatMessageInput> =
                    serde_json::from_value(case["messages"].clone()).unwrap();
                client.chat(&messages).unwrap()
            };
            assert_eq!(text, "已收到");
            let request = server.join().unwrap();
            let expected = case["request"]["body_json"].as_str().unwrap();
            assert!(
                request.body == expected.as_bytes(),
                "{protocol} {mode} request differs"
            );
        }
    }
}
