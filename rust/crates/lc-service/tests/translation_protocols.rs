#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::{ApiProfile, http_transport::WinHttpClient};
use lc_service::translation::{ApiTranslator, TRANSLATION_PROMPT};
use lc_translation::Translator;
use serde_json::{Value, json};

fn profile(url: String, protocol: &str) -> ApiProfile {
    serde_json::from_value(json!({"id":"fixture","name":"fixture","base_url":url,"model":"fixture-model","api_key":"sk-test-fake-01","protocol":protocol})).unwrap()
}

fn serve(listener: TcpListener, response: Value) -> (String, Vec<u8>) {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "no loopback request");
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line);
    }
    let length = headers
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("Content-Length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let raw = response.to_string();
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",raw.len(),raw).unwrap();
    (headers, body)
}

#[test]
fn test_translation_uses_existing_wire_protocol_without_meeting_prompt() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/step3/translation.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let protocol = case["protocol"].as_str().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
        let translator =
            ApiTranslator::new(&profile(url, protocol), Arc::new(WinHttpClient)).unwrap();
        let translate = || {
            translator.translate(
                case["text"].as_str().unwrap(),
                case["source_language"].as_str().unwrap(),
                case["target_language"].as_str().unwrap(),
            )
        };
        if case["request"].is_null() {
            assert_eq!(translate().unwrap(), case["result"].as_str().unwrap());
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            continue;
        }
        assert_eq!(TRANSLATION_PROMPT, case["system_prompt"].as_str().unwrap());
        let result = &case["result"];
        let response = match protocol {
            "chat_completions" => {
                json!({"choices":[{"finish_reason":"stop","message":{"content":result}}]})
            }
            "responses" => {
                json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":result}]}]})
            }
            "anthropic" => {
                json!({"type":"message","stop_reason":"end_turn","content":[{"type":"text","text":result}]})
            }
            _ => unreachable!(),
        };
        let server = thread::spawn(move || serve(listener, response));
        assert_eq!(translate().unwrap(), result.as_str().unwrap());
        let (headers, body) = server.join().unwrap();
        assert_eq!(
            body,
            case["request"]["body_json"].as_str().unwrap().as_bytes(),
            "{}",
            case["id"]
        );
        let path = case["request"]["url"]
            .as_str()
            .unwrap()
            .strip_prefix("https://fixture.invalid")
            .unwrap();
        assert_eq!(
            headers.lines().next().unwrap(),
            format!("POST {path} HTTP/1.1")
        );
        let headers = headers.to_ascii_lowercase();
        assert!(headers.contains(concat!("user-agent: yanchuan/", env!("CARGO_PKG_VERSION"))));
        assert!(headers.contains("accept: application/json"));
        if protocol == "anthropic" {
            assert!(headers.contains("x-api-key: sk-test-fake-01"));
            assert!(headers.contains("anthropic-version: 2023-06-01"));
        } else {
            assert!(headers.contains("authorization: bearer sk-test-fake-01"));
        }
    }
}

#[test]
fn translation_protocol_errors_use_translation_wording() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let translator =
        ApiTranslator::new(&profile(url, "chat_completions"), Arc::new(WinHttpClient)).unwrap();
    let server = thread::spawn(move || {
        serve(
            listener,
            json!({"choices":[{"finish_reason":"length","message":{"content":"sk-test-fake-01"}}]}),
        )
    });
    let error = translator.translate("测试", "zh", "en").unwrap_err();
    server.join().unwrap();
    assert_eq!(
        error,
        "翻译输出达到长度限制，本次未更新进度，请缩短翻译间隔后重试。"
    );
    assert!(!error.contains("sk-test-fake-01"));
}
