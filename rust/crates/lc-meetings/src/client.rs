use std::io::{self, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_pycompat::{JsonOptions, json_dumps, strip};
use serde_json::{Number, Value};

use crate::agent_process::AgentProcessSpawner;
use crate::chat::{ChatClient, ChatMessageInput};
use crate::http_transport::{
    API_RESPONSE_LIMIT, HttpCancellationScope, HttpClient, HttpRequest, HttpResponse,
    RedirectPolicy, USER_AGENT,
};
use crate::local_agent::{LocalAgentClient, LocalAgentSettings};
use crate::prompts::summary_input;
use crate::protocols::{
    SummaryWireProtocol, endpoint_url, summary_wire_protocol, validate_api_url,
};
use crate::worker::SummaryClient;
use crate::{MeetingError, Result, TranscriptEntry};

const CONNECTION_FAILED: &str = "AI 服务连接失败或超时，请重试或切换模型。";
const INVALID_JSON: &str = "总结服务返回了无法解析的响应";
const RESPONSE_TOO_LARGE: &str = "AI 服务响应超过大小限制，本次未更新进度。";
const ONLY_REASONING: &str = "模型仅返回推理过程，没有生成正文；请降低思考强度或切换模型。";
const EMPTY_TEXT: &str = "API 返回成功状态但正文为空，请重试或检查渠道的模型/协议配置。";

#[derive(Clone, PartialEq)]
pub struct SummarySettings {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout: Duration,
    pub system_prompt: String,
    pub protocol: String,
    pub reasoning_effort: String,
}

impl SummarySettings {
    pub fn validate(&self) -> Result<()> {
        validate_api_url(&self.base_url).map_err(|error| {
            MeetingError::new(error.code, redact(&error.message, &self.api_key))
        })?;
        summary_wire_protocol(&self.protocol)?;
        if strip(&self.model).is_empty()
            || strip(&self.api_key).is_empty()
            || self.timeout.is_zero()
        {
            return Err(MeetingError::request_failed(
                "总结模型、密钥和超时时间需要有效配置",
            ));
        }
        if strip(&self.system_prompt).is_empty() {
            return Err(MeetingError::request_failed("总结提示词不能为空"));
        }
        if !matches!(
            self.reasoning_effort.as_str(),
            "default" | "none" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err(MeetingError::request_failed("不支持的思考强度"));
        }
        Ok(())
    }
}

pub enum InferenceSettings {
    Http(SummarySettings),
    LocalAgent(LocalAgentSettings),
}

pub struct HttpSummaryClient {
    settings: SummarySettings,
    http: Arc<dyn HttpClient>,
    wire: &'static dyn SummaryWireProtocol,
    url: String,
}

impl HttpSummaryClient {
    pub fn new(settings: SummarySettings, http: Arc<dyn HttpClient>) -> Result<Self> {
        settings.validate()?;
        let wire = summary_wire_protocol(&settings.protocol)?;
        let url = endpoint_url(&settings.base_url, wire.endpoint())?;
        Ok(Self {
            settings,
            http,
            wire,
            url,
        })
    }

    pub fn generate(&self, content: &str) -> Result<String> {
        self.generate_with_cancel(content, None)
    }

    pub fn chat_cancellable(
        &self,
        messages: &[ChatMessageInput],
        cancelled: &AtomicBool,
    ) -> Result<String> {
        self.chat_with_cancel(messages, Some(cancelled))
    }

    pub fn generate_with_cancel(
        &self,
        content: &str,
        cancelled: Option<&AtomicBool>,
    ) -> Result<String> {
        let body = self
            .wire
            .body(&self.settings.model, &self.settings.system_prompt, content);
        self.request(&body, cancelled)
            .map(|text| redact(&text, &self.settings.api_key))
    }

    fn chat_with_cancel(
        &self,
        messages: &[ChatMessageInput],
        cancelled: Option<&AtomicBool>,
    ) -> Result<String> {
        let body = self.wire.conversation_body(
            &self.settings.model,
            &self.settings.system_prompt,
            messages,
            &self.settings.reasoning_effort,
        );
        self.request(&body, cancelled)
            .map(|text| redact_chat(&text, &self.settings.api_key))
    }

    fn request(&self, body: &Value, cancelled: Option<&AtomicBool>) -> Result<String> {
        let started = Instant::now();
        let protocol = &self.settings.protocol;
        diagnostic(format_args!("ai request started protocol={protocol}"));
        let result = if let Some(cancelled) = cancelled {
            if cancelled.load(Ordering::Acquire) {
                Err(cancelled_error())
            } else {
                let scope = self.http.cancellation_scope();
                thread::scope(|threads| {
                    let (done, watch) = mpsc::channel::<()>();
                    let cancellation = Arc::clone(&scope);
                    thread::Builder::new()
                        .name("ai-request-cancel".into())
                        .spawn_scoped(threads, move || {
                            while watch.recv_timeout(Duration::from_millis(20))
                                == Err(mpsc::RecvTimeoutError::Timeout)
                            {
                                if cancelled.load(Ordering::Acquire) {
                                    let _ =
                                        catch_unwind(AssertUnwindSafe(|| cancellation.cancel()));
                                    break;
                                }
                            }
                        })
                        .map_err(|_| summary_error(CONNECTION_FAILED))?;
                    let result = self.perform_request(body, started, Some(scope.as_ref()));
                    drop(done);
                    if cancelled.load(Ordering::Acquire) {
                        Err(cancelled_error())
                    } else {
                        result
                    }
                })
            }
        } else {
            self.perform_request(body, started, None)
        };
        diagnostic(format_args!(
            "ai request ended protocol={protocol} elapsed={:.3}s",
            started.elapsed().as_secs_f64()
        ));
        result
    }

    fn perform_request(
        &self,
        body: &Value,
        started: Instant,
        cancellation: Option<&dyn HttpCancellationScope>,
    ) -> Result<String> {
        let body = json_dumps(
            body,
            JsonOptions {
                ensure_ascii: false,
                ..JsonOptions::default()
            },
        )
        .expect("request bodies contain only JSON strings, objects, arrays and integer limits")
        .into_bytes();
        let mut headers = vec![
            ("User-Agent".into(), USER_AGENT.into()),
            ("Accept".into(), "application/json".into()),
        ];
        headers.extend(self.wire.headers(&self.settings.api_key));
        headers.push(("Content-Type".into(), "application/json".into()));
        let timeout = remaining(self.settings.timeout, started)?;
        let request = HttpRequest {
            method: "POST".into(),
            url: self.url.clone(),
            headers,
            body,
            connect_timeout: timeout,
            io_timeout: timeout,
            total_timeout: Some(timeout),
            redirects: RedirectPolicy::Never,
        };
        let exchange = self.http.prepare(request).map_err(transport_error)?;
        remaining(self.settings.timeout, started)?;
        let handle = exchange.cancellation();
        if let Some(scope) = cancellation {
            scope.register_exchange(Arc::downgrade(&handle));
            if scope.is_cancelled() {
                return Err(cancelled_error());
            }
        }
        let response = exchange.send().map_err(transport_error)?;
        remaining(self.settings.timeout, started)?;
        if !(200..300).contains(&response.status) {
            return Err(status_error(&response));
        }
        let raw = read_response(response, self.settings.timeout, started)?;
        drop(handle);
        let payload = parse_json(&raw).ok_or_else(|| summary_error(INVALID_JSON))?;
        let counters = response_diagnostic(&payload);
        diagnostic(format_args!(
            "ai response received protocol={} bytes={} messages={} text_blocks={} reasoning_items={} output_tokens={} reasoning_tokens={} input_tokens={} cached_tokens={}",
            self.settings.protocol,
            raw.len(),
            counters.messages,
            counters.text_blocks,
            counters.reasoning_items,
            DisplayToken(counters.output_tokens.as_ref()),
            DisplayToken(counters.reasoning_tokens.as_ref()),
            DisplayToken(counters.input_tokens.as_ref()),
            DisplayToken(counters.cached_tokens.as_ref()),
        ));
        let text = self.wire.extract(&payload)?;
        let Some(text) = text.filter(|text| !strip(text).is_empty()) else {
            let only_reasoning = counters
                .reasoning_tokens
                .as_ref()
                .is_some_and(|tokens| tokens.as_u64() != Some(0))
                && counters.reasoning_tokens == counters.output_tokens;
            return Err(summary_error(if only_reasoning {
                ONLY_REASONING
            } else {
                EMPTY_TEXT
            }));
        };
        Ok(strip(&normalize_html_space(&text)).to_owned())
    }
}

impl SummaryClient for HttpSummaryClient {
    fn model(&self) -> &str {
        &self.settings.model
    }

    fn redact(&self, message: &str) -> String {
        redact(message, &self.settings.api_key)
    }

    fn summarize(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous_summary: &str,
    ) -> Result<String> {
        self.generate(&summary_input(title, entries, previous_summary))
    }

    fn summarize_cancellable(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous_summary: &str,
        cancelled: &AtomicBool,
    ) -> Result<String> {
        self.generate_with_cancel(
            &summary_input(title, entries, previous_summary),
            Some(cancelled),
        )
    }
}

impl ChatClient for HttpSummaryClient {
    fn model(&self) -> &str {
        SummaryClient::model(self)
    }

    fn chat(&self, messages: &[ChatMessageInput]) -> Result<String> {
        self.chat_with_cancel(messages, None)
    }

    fn stream_chat(
        &self,
        messages: &[ChatMessageInput],
        cancelled: &AtomicBool,
        _on_delta: Option<&mut dyn FnMut(&str)>,
        _request_id: &str,
    ) -> Result<String> {
        self.chat_cancellable(messages, cancelled)
    }
}

pub type ChatSummaryClient = HttpSummaryClient;

pub fn create_summary_client(
    settings: InferenceSettings,
    http: Arc<dyn HttpClient>,
    spawner: Arc<dyn AgentProcessSpawner>,
) -> Result<Arc<dyn SummaryClient>> {
    match settings {
        InferenceSettings::Http(settings) => Ok(Arc::new(HttpSummaryClient::new(settings, http)?)),
        InferenceSettings::LocalAgent(settings) => {
            Ok(Arc::new(LocalAgentClient::new(settings, spawner)?))
        }
    }
}

pub fn create_chat_client(
    settings: InferenceSettings,
    http: Arc<dyn HttpClient>,
    spawner: Arc<dyn AgentProcessSpawner>,
) -> Result<Arc<dyn ChatClient>> {
    match settings {
        InferenceSettings::Http(settings) => Ok(Arc::new(HttpSummaryClient::new(settings, http)?)),
        InferenceSettings::LocalAgent(settings) => {
            Ok(Arc::new(LocalAgentClient::new(settings, spawner)?))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseDiagnostic {
    pub output_tokens: Option<Number>,
    pub reasoning_tokens: Option<Number>,
    pub input_tokens: Option<Number>,
    pub cached_tokens: Option<Number>,
    pub messages: usize,
    pub text_blocks: usize,
    pub reasoning_items: usize,
}

pub fn response_diagnostic(payload: &Value) -> ResponseDiagnostic {
    let usage = &payload["usage"];
    let output_details = usage
        .get("output_tokens_details")
        .unwrap_or(&usage["completion_tokens_details"]);
    let input_details = usage
        .get("input_tokens_details")
        .unwrap_or(&usage["prompt_tokens_details"]);
    let mut diagnostic = ResponseDiagnostic {
        output_tokens: token_count(
            usage
                .get("output_tokens")
                .unwrap_or(&usage["completion_tokens"]),
        ),
        reasoning_tokens: token_count(&output_details["reasoning_tokens"]),
        input_tokens: token_count(usage.get("input_tokens").unwrap_or(&usage["prompt_tokens"])),
        cached_tokens: token_count(input_details.get("cached_tokens").unwrap_or_else(|| {
            usage
                .get("prompt_cache_hit_tokens")
                .unwrap_or(&usage["cache_read_input_tokens"])
        })),
        messages: 0,
        text_blocks: 0,
        reasoning_items: 0,
    };
    for item in array(&payload["output"]) {
        match item["type"].as_str() {
            Some("message") => {
                diagnostic.messages += 1;
                diagnostic.text_blocks += array(&item["content"])
                    .iter()
                    .filter(|block| block["type"] == "output_text")
                    .count();
            }
            Some("reasoning") => diagnostic.reasoning_items += 1,
            _ => (),
        }
    }
    diagnostic
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn token_count(value: &Value) -> Option<Number> {
    let Value::Number(number) = value else {
        return None;
    };
    // With arbitrary_precision an integer may exceed u64. A JSON float or exponent
    // still has punctuation in its lexical form, even when its value is integral.
    let digits = number.as_str();
    if digits == "-0" {
        return Some(Number::from(0));
    }
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| number.clone())
}

struct DisplayToken<'a>(Option<&'a Number>);

impl std::fmt::Display for DisplayToken<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(token) => token.fmt(formatter),
            None => formatter.write_str("None"),
        }
    }
}

fn diagnostic(message: std::fmt::Arguments<'_>) {
    // Only fixed labels, elapsed times and numeric counters reach this sink.
    let _ = writeln!(io::stderr().lock(), "{message}");
}

pub fn read_response(
    mut response: HttpResponse,
    timeout: Duration,
    started: Instant,
) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        remaining(timeout, started)?;
        let count = buffer.len().min(API_RESPONSE_LIMIT + 1 - raw.len());
        let read = response.body.read(&mut buffer[..count]).map_err(|error| {
            if error.kind() == io::ErrorKind::ConnectionAborted {
                cancelled_error()
            } else {
                summary_error(CONNECTION_FAILED)
            }
        })?;
        remaining(timeout, started)?;
        if read == 0 {
            return Ok(raw);
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > API_RESPONSE_LIMIT {
            return Err(summary_error(RESPONSE_TOO_LARGE));
        }
    }
}

fn remaining(timeout: Duration, started: Instant) -> Result<Duration> {
    let remaining = timeout.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        Err(summary_error(CONNECTION_FAILED))
    } else {
        Ok(remaining)
    }
}

fn transport_error(error: MeetingError) -> MeetingError {
    if error.code == "cancelled" {
        cancelled_error()
    } else {
        summary_error(CONNECTION_FAILED)
    }
}

fn cancelled_error() -> MeetingError {
    MeetingError::new("cancelled", "已取消")
}

fn summary_error(message: impl Into<String>) -> MeetingError {
    MeetingError::new("summary_error", message)
}

fn status_error(response: &HttpResponse) -> MeetingError {
    let detail = match response.status {
        403 if response
            .header("Content-Type")
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
            || response.header("cf-mitigated") == Some("challenge") =>
        {
            "请求被网关或防护页面拦截，请检查服务端访问规则"
        }
        401 => "认证失败，请检查 API 密钥",
        403 => "访问被拒绝，请检查 API 密钥权限及服务端访问规则",
        _ => "服务请求失败",
    };
    summary_error(format!("AI 服务：{detail}（HTTP {}）。", response.status))
}

fn redact_chat(text: &str, key: &str) -> String {
    fn scrub(value: &mut Value, key: &str) {
        match value {
            Value::String(s) => *s = redact(s, key),
            Value::Array(values) => {
                for v in values {
                    scrub(v, key)
                }
            }
            Value::Object(fields) => {
                for (field, mut v) in std::mem::take(fields) {
                    if !matches!(
                        (field.as_str(), v.as_str()),
                        (
                            "action",
                            Some("search" | "read" | "answer" | "directory" | "scan")
                        ) | ("mode", Some("global" | "targeted"))
                    ) {
                        scrub(&mut v, key);
                    }
                    let name = match field.as_str() {
                        "text" | "citations" | "action" | "terms" | "cursor" | "findings"
                        | "mode" => field,
                        _ => redact(&field, key),
                    };
                    fields.insert(name, v);
                }
            }
            _ => {}
        }
    }
    let content = text
        .strip_prefix("```")
        .and_then(|s| s.strip_suffix("```"))
        .map(|s| s.strip_prefix("json").unwrap_or(s).trim())
        .unwrap_or(text);
    if let Ok(mut value @ Value::Object(_)) = serde_json::from_str::<Value>(content) {
        scrub(&mut value, key);
        return value.to_string();
    }
    redact(text, key)
}

#[test]
fn redaction_preserves_chat_contract() {
    for key in ["x", "1", "answer"] {
        let text = redact_chat(
            r#"{"action":"answer","text":"x1answer","citations":[1]}"#,
            key,
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["action"], "answer");
        assert_eq!(value["citations"][0], 1);
        assert!(value["text"].as_str().unwrap().contains("[redacted]"));
    }
}

fn redact(text: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        text.to_owned()
    } else {
        text.replace(api_key, "[redacted]")
    }
}

fn normalize_html_space(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, entity)) = rest.split_once('&') {
        result.push_str(before);
        let bytes = entity.as_bytes();
        let end = match bytes {
            [b'#', b'x' | b'X', digits @ ..] => numeric_entity(digits, b"20;").map(|end| end + 2),
            [b'#', digits @ ..] => numeric_entity(digits, b"32;").map(|end| end + 1),
            _ => named_space_entity(entity),
        };
        if let Some(end) = end {
            result.push(' ');
            rest = &entity[end..];
        } else {
            result.push('&');
            rest = entity;
        }
    }
    result.push_str(rest);
    result
}

fn named_space_entity(entity: &str) -> Option<usize> {
    let mut chars = entity.char_indices();
    for letter in ['n', 'b', 's', 'p'] {
        let (_, candidate) = chars.next()?;
        if !lc_pycompat::ignorecase_matches(letter).contains(&candidate) {
            return None;
        }
    }
    let (end, semicolon) = chars.next()?;
    (semicolon == ';').then_some(end + 1)
}

fn numeric_entity(digits: &[u8], ending: &[u8]) -> Option<usize> {
    let leading_zeroes = digits.iter().take_while(|&&byte| byte == b'0').count();
    digits[leading_zeroes..]
        .starts_with(ending)
        .then_some(leading_zeroes + ending.len())
}

// Python's json.loads accepts UTF-8, UTF-16 and UTF-32 byte streams, with or without a BOM.
fn parse_json(raw: &[u8]) -> Option<Value> {
    let (raw, width, big_endian) = match raw {
        [0x00, 0x00, 0xfe, 0xff, rest @ ..] => (rest, 4, true),
        [0xff, 0xfe, 0x00, 0x00, rest @ ..] => (rest, 4, false),
        [0xfe, 0xff, rest @ ..] => (rest, 2, true),
        [0xff, 0xfe, rest @ ..] => (rest, 2, false),
        [0xef, 0xbb, 0xbf, rest @ ..] => (rest, 1, false),
        [0, 0, _, _, ..] => (raw, 4, true),
        [_, 0, 0, 0, ..] => (raw, 4, false),
        [0, _, ..] => (raw, 2, true),
        [_, 0, ..] => (raw, 2, false),
        _ => (raw, 1, false),
    };
    match width {
        1 => serde_json::from_slice(raw).ok(),
        2 if raw.len() % 2 == 0 => {
            let words = raw.as_chunks::<2>().0.iter().map(|&word| {
                if big_endian {
                    u16::from_be_bytes(word)
                } else {
                    u16::from_le_bytes(word)
                }
            });
            let text = char::decode_utf16(words)
                .collect::<std::result::Result<String, _>>()
                .ok()?;
            serde_json::from_str(&text).ok()
        }
        4 if raw.len() % 4 == 0 => {
            let text = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&word| {
                    char::from_u32(if big_endian {
                        u32::from_be_bytes(word)
                    } else {
                        u32::from_le_bytes(word)
                    })
                })
                .collect::<Option<String>>()?;
            serde_json::from_str(&text).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_space_entities_match_python_re_ignorecase() {
        // Expected output of re.sub(r"&(?:\#x0*20|\#0*32|nbsp);", " ", text, flags=re.IGNORECASE).
        for (text, expected) in [
            ("&#x20;&#X00020;&#32;&#00032;&NbSp;&nbſp;", "      "),
            ("中文&&#x20;🫨&NBSP;末尾", "中文& 🫨 末尾"),
            (
                "&lt; &amp; &#xA0; &#160; &nbsp &#x２０; &#３２;",
                "&lt; &amp; &#xA0; &#160; &nbsp &#x２０; &#３２;",
            ),
            (
                "&#x00201; &#0320; &#x; &#; &nbspp; &#-32; &",
                "&#x00201; &#0320; &#x; &#; &nbspp; &#-32; &",
            ),
        ] {
            assert_eq!(normalize_html_space(text), expected);
        }
    }
}
