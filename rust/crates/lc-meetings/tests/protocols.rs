#[path = "support/golden.rs"]
mod golden;

use lc_meetings::TranscriptEntry;
use lc_meetings::chat::{CHAT_SYSTEM_PROMPT, ChatMessageInput};
use lc_meetings::client::SummarySettings;
use lc_meetings::prompts::{SUMMARY_SYSTEM_PROMPT, summary_input};
use lc_meetings::protocols::{summary_wire_protocol, text_blocks};
use lc_pycompat::{JsonOptions, json_dumps};
use serde_json::{Value, json};
use std::time::Duration;

fn wire_json(value: &Value) -> String {
    json_dumps(
        value,
        JsonOptions {
            ensure_ascii: false,
            ..JsonOptions::default()
        },
    )
    .unwrap()
}

fn string<'a>(case: &'a Value, key: &str) -> &'a str {
    case[key].as_str().unwrap()
}

#[test]
fn test_conversation_model_and_reasoning_wire_only_affect_chat() {
    let fixture = golden::load("lc-meetings", "http_requests.json");
    let all_cases = fixture["cases"].as_array().unwrap();
    assert_eq!(all_cases.len(), 45);
    let model = string(&fixture["parameters"], "model");
    for case in all_cases {
        let wire = summary_wire_protocol(string(case, "protocol")).unwrap();
        let system = string(case, "system_prompt");
        let body = match string(case, "operation") {
            "summary" => {
                assert_eq!(system.as_bytes(), SUMMARY_SYSTEM_PROMPT.as_bytes());
                wire.body(model, SUMMARY_SYSTEM_PROMPT, string(case, "content"))
            }
            operation => {
                if operation == "chat" {
                    assert_eq!(system.as_bytes(), CHAT_SYSTEM_PROMPT.as_bytes());
                }
                let messages: Vec<ChatMessageInput> =
                    serde_json::from_value(case["messages"].clone()).unwrap();
                wire.conversation_body(model, system, &messages, string(case, "reasoning_effort"))
            }
        };
        assert_eq!(
            wire_json(&body).as_bytes(),
            string(&case["request"], "body_json").as_bytes(),
            "{}",
            case["id"]
        );
    }
}

#[test]
fn summary_prompts_and_inputs_match_python_bytes() {
    let fixture = golden::load("lc-meetings", "summary_prompts.json");
    for case in fixture["cases"].as_array().unwrap() {
        let entries: Vec<TranscriptEntry> =
            serde_json::from_value(case["entries"].clone()).unwrap();
        let previous = string(case, "previous_summary");
        assert_eq!(
            previous.chars().count() as u64,
            case["previous_codepoints"].as_u64().unwrap()
        );
        let input = summary_input(string(case, "title"), &entries, previous);
        assert_eq!(input.as_bytes(), string(case, "content").as_bytes());
        assert_eq!(
            SUMMARY_SYSTEM_PROMPT.as_bytes(),
            string(case, "system_prompt").as_bytes()
        );
    }
}

#[test]
fn compression_messages_keep_python_payload_bytes_in_every_protocol() {
    let fixture = golden::load("lc-meetings", "compression.json");
    let http = golden::load("lc-meetings", "http_requests.json");
    for case in fixture["cases"].as_array().unwrap() {
        let requests = case["requests"].as_array().unwrap();
        let expected = case["request_jsons"].as_array().unwrap();
        assert_eq!(requests.len(), expected.len());
        if case["id"] == "split-large-message" {
            assert!(requests.len() > 1);
        }
        for (request, expected) in requests.iter().zip(expected) {
            let messages: Vec<ChatMessageInput> = serde_json::from_value(request.clone()).unwrap();
            for protocol in ["chat_completions", "responses", "anthropic"] {
                let body = summary_wire_protocol(protocol).unwrap().conversation_body(
                    string(&http["parameters"], "model"),
                    string(case, "system_prompt"),
                    &messages,
                    "high",
                );
                let embedded = match protocol {
                    "chat_completions" => {
                        Value::Array(body["messages"].as_array().unwrap()[1..].to_vec())
                    }
                    "responses" => body["input"].clone(),
                    _ => body["messages"].clone(),
                };
                assert_eq!(
                    wire_json(&embedded).as_bytes(),
                    expected.as_str().unwrap().as_bytes()
                );
                if case["id"] == "short" {
                    let request_case = golden::case(&http, &format!("{protocol}-compression-high"));
                    assert_eq!(
                        wire_json(&body).as_bytes(),
                        string(&request_case["request"], "body_json").as_bytes()
                    );
                }
            }
        }
    }
}

#[test]
fn translation_requests_match_python_bytes() {
    let fixture = golden::load("lc-service", "translation.json");
    let mut count = 0;
    for case in fixture["cases"].as_array().unwrap() {
        if case["request"].is_null() {
            continue;
        }
        count += 1;
        let target = match string(case, "target_language") {
            "zh" => "简体中文",
            "ja" => "日本語",
            "en" => "English",
            _ => unreachable!(),
        };
        let content = wire_json(&json!({
            "text": case["text"],
            "source_language": case["source_language"],
            "target_language": target,
        }));
        let body = summary_wire_protocol(string(case, "protocol"))
            .unwrap()
            .body(
                string(&fixture["parameters"], "model"),
                string(case, "system_prompt"),
                &content,
            );
        assert_eq!(
            wire_json(&body).as_bytes(),
            string(&case["request"], "body_json").as_bytes(),
            "{}",
            case["id"]
        );
    }
    assert_eq!(count, 9);
}

#[test]
fn extraction_checks_completion_and_only_joins_allowed_text() {
    let chat = summary_wire_protocol("chat_completions").unwrap();
    assert_eq!(
        chat.extract(&json!({"choices": [{"message":{"content": [
            {"text":"第一段"}, {"type":"reasoning","text":"hidden"}, {"type":"text","text":"第二段"}
        ]}}]}))
        .unwrap()
        .as_deref(),
        Some("第一段\n第二段")
    );
    assert_eq!(
        chat.extract(&json!({"choices": [{"message":{"content": null}}]}))
            .unwrap(),
        None
    );
    let responses = summary_wire_protocol("responses").unwrap();
    assert_eq!(responses.extract(&json!({"status":"completed","error":{},"output":[
        {"type":"reasoning"},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"第一段"}]},
        {"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"第二段"}]}
    ]})).unwrap().as_deref(), Some("第一段\n第二段"));
    let anthropic = summary_wire_protocol("anthropic").unwrap();
    assert_eq!(
        anthropic
            .extract(
                &json!({"type":"message","stop_reason":"stop_sequence","content":[
                    {"type":"thinking","thinking":"hidden"},{"type":"text","text":"正文"}
                ]})
            )
            .unwrap()
            .as_deref(),
        Some("正文")
    );
    for (protocol, payload, expected) in [
        (chat, json!([]), "总结服务返回了无效的响应结构"),
        (chat, json!({"choices":[]}), "总结响应缺少有效的文字内容"),
        (
            chat,
            json!({"choices":[null]}),
            "总结服务返回了无效的响应结构",
        ),
        (
            chat,
            json!({"choices":[{"finish_reason":"length"}]}),
            "总结输出达到长度限制，本次未更新进度，请缩短总结间隔后重试。",
        ),
        (
            chat,
            json!({"choices":[{"finish_reason":"tool_calls"}]}),
            "总结未正常完成，本次未更新总结进度。",
        ),
        (
            chat,
            json!({"choices":[{"message":{"refusal":"declined"}}]}),
            "总结未返回完整正文，本次未更新总结进度。",
        ),
        (
            chat,
            json!({"choices":[{"message":{"tool_calls":[{}]}}]}),
            "总结未返回完整正文，本次未更新总结进度。",
        ),
        (
            responses,
            json!({"status":"completed","output":[{"type":"message","role":"user"}]}),
            "总结返回了非正文内容，本次未更新总结进度。",
        ),
        (
            responses,
            json!({"status":"completed","output":[{"type":"message","role":"assistant","status":null}]}),
            "总结输出不完整，本次未更新总结进度。",
        ),
        (
            anthropic,
            json!({"type":"message","stop_reason":"model_context_window_exceeded"}),
            "总结输出不完整，本次未更新总结进度。",
        ),
    ] {
        let error = protocol.extract(&payload).unwrap_err();
        assert_eq!(error.code, "summary_error");
        assert_eq!(error.message, expected);
    }
    assert_eq!(
        text_blocks(&json!([{"type":"refusal"}]), &["text"])
            .unwrap_err()
            .message,
        "总结服务拒绝了本次请求，本次未更新总结进度。"
    );
    assert_eq!(
        text_blocks(&json!([{"text":3}]), &["text"])
            .unwrap_err()
            .message,
        "总结响应的文字内容无效"
    );
}

#[test]
fn settings_validate_in_python_order() {
    let mut settings = SummarySettings {
        base_url: "custom://invalid".into(),
        model: "\u{1f}".into(),
        api_key: "sk-test-fake-01".into(),
        timeout: Duration::ZERO,
        system_prompt: " ".into(),
        protocol: "unknown".into(),
        reasoning_effort: "invalid".into(),
    };
    let error = |settings: &SummarySettings| settings.validate().unwrap_err().message;
    assert_eq!(
        error(&settings),
        "总结 API 地址无效，请填写不含密钥或查询参数的 HTTP(S) 地址"
    );
    settings.base_url = "http://127.0.0.1:90000/v1".into();
    assert_eq!(error(&settings), "总结 API 端口无效");
    settings.base_url = "http://127.0.0.1:1/v1".into();
    assert_eq!(error(&settings), "不支持的总结 API 协议");
    settings.protocol = "responses".into();
    assert_eq!(error(&settings), "总结模型、密钥和超时时间需要有效配置");
    settings.model = "fixture".into();
    assert_eq!(error(&settings), "总结模型、密钥和超时时间需要有效配置");
    settings.timeout = Duration::from_secs(90);
    assert_eq!(error(&settings), "总结提示词不能为空");
    settings.system_prompt = SUMMARY_SYSTEM_PROMPT.into();
    assert_eq!(error(&settings), "不支持的思考强度");
    settings.reasoning_effort = "max".into();
    settings.validate().unwrap();
}
