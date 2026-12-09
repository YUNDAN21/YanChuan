use std::net::{Ipv4Addr, Ipv6Addr};

use lc_pycompat::strip;
use serde_json::{Map, Value, json};

use crate::chat::ChatMessageInput;
use crate::http_transport::{Headers, USER_AGENT};
use crate::unicode_data::NFKC_URL_DELIMITERS;
use crate::{MeetingError, Result};

const INVALID_URL: &str = "总结 API 地址无效，请填写不含密钥或查询参数的 HTTP(S) 地址";
const INVALID_PORT: &str = "总结 API 端口无效";

pub(crate) fn normalize_url(url: &str) -> String {
    strip(url)
        .trim_start_matches(|c: char| c <= ' ')
        .replace(['\t', '\r', '\n'], "")
}

pub(crate) struct HttpUrl<'a> {
    pub(crate) secure: bool,
    pub(crate) authority: &'a str,
    pub(crate) host: &'a str,
    pub(crate) port: Option<u16>,
    pub(crate) path: &'a str,
    pub(crate) query: &'a str,
}

impl<'a> HttpUrl<'a> {
    pub(crate) fn parse(url: &'a str, allow_query: bool) -> Result<Self> {
        let invalid = || MeetingError::request_failed(INVALID_URL);
        let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
        let secure = scheme.eq_ignore_ascii_case("https");
        let boundary = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, target) = rest.split_at(boundary);
        let has_open = authority.contains('[');
        let has_close = authority.contains(']');
        if has_open != has_close {
            return Err(MeetingError::request_failed("Invalid IPv6 URL"));
        }
        let (credentials, host_and_port) = match authority.rsplit_once('@') {
            Some((credentials, host)) => (Some(credentials), host),
            None => (None, authority),
        };
        let (host, port) = split_host(host_and_port, has_open)?;
        if authority
            .chars()
            .any(|c| NFKC_URL_DELIMITERS.binary_search(&c).is_ok())
        {
            if credentials.is_some() {
                return Err(invalid());
            }
            return Err(MeetingError::request_failed(format!(
                "netloc '{authority}' contains invalid characters under NFKC normalization"
            )));
        }
        if (!secure && !scheme.eq_ignore_ascii_case("http"))
            || host.is_empty()
            || credentials.is_some()
        {
            return Err(invalid());
        }
        let (target, fragment) = target.split_once('#').unwrap_or((target, ""));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if !fragment.is_empty() || (!allow_query && !query.is_empty()) {
            return Err(invalid());
        }
        let port = match port.filter(|port| !port.is_empty()) {
            Some(port) => {
                if !port.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(MeetingError::request_failed(INVALID_PORT));
                }
                let digits = port.trim_start_matches('0');
                Some(if digits.is_empty() {
                    0
                } else {
                    digits
                        .parse()
                        .map_err(|_| MeetingError::request_failed(INVALID_PORT))?
                })
            }
            None => None,
        };
        Ok(Self {
            secure,
            authority,
            host,
            port,
            path,
            query,
        })
    }
}

fn split_host(value: &str, has_brackets: bool) -> Result<(&str, Option<&str>)> {
    let unbracketed = || match value.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (value, None),
    };
    if !has_brackets {
        return Ok(unbracketed());
    }
    let invalid = || MeetingError::request_failed("Invalid IPv6 URL");
    let (host, port) = match value.split_once('[') {
        Some(("", rest)) => {
            let (host, tail) = rest.split_once(']').ok_or_else(invalid)?;
            (
                host,
                if tail.is_empty() {
                    None
                } else {
                    Some(tail.strip_prefix(':').ok_or_else(invalid)?)
                },
            )
        }
        Some(_) => return Err(invalid()),
        None => unbracketed(),
    };
    if let Some(future) = host.strip_prefix('v') {
        if !future.split_once('.').is_some_and(|(version, address)| {
            !version.is_empty()
                && version.bytes().all(|byte| byte.is_ascii_hexdigit())
                && !address.is_empty()
        }) {
            return Err(MeetingError::request_failed("IPvFuture address is invalid"));
        }
    } else if host.parse::<Ipv4Addr>().is_ok() {
        return Err(MeetingError::request_failed(
            "An IPv4 address cannot be in brackets",
        ));
    } else {
        let (ip, scope) = host.split_once('%').unwrap_or((host, ""));
        if ip.parse::<Ipv6Addr>().is_err()
            || (host.contains('%') && (scope.is_empty() || scope.contains('%')))
        {
            return Err(MeetingError::request_failed(
                format!("{host:?} does not appear to be an IPv4 or IPv6 address").replace('"', "'"),
            ));
        }
    }
    Ok((host, port))
}

/// Validate the base URL before binding a provider protocol.
pub trait SummaryWireProtocol: Send + Sync {
    fn endpoint(&self) -> &'static str;
    fn headers(&self, api_key: &str) -> Headers;
    fn body(&self, model: &str, system_prompt: &str, content: &str) -> serde_json::Value;
    fn conversation_body(
        &self,
        model: &str,
        system_prompt: &str,
        messages: &[crate::chat::ChatMessageInput],
        reasoning_effort: &str,
    ) -> serde_json::Value;
    fn extract(&self, payload: &serde_json::Value) -> Result<Option<String>>;
}

pub fn summary_wire_protocol(protocol: &str) -> Result<&'static dyn SummaryWireProtocol> {
    match protocol {
        "chat_completions" => Ok(&Wire::ChatCompletions),
        "responses" => Ok(&Wire::Responses),
        "anthropic" => Ok(&Wire::Anthropic),
        _ => Err(MeetingError::request_failed("不支持的总结 API 协议")),
    }
}

pub fn object_response(payload: &Value) -> Result<&Map<String, Value>> {
    payload
        .as_object()
        .ok_or_else(|| summary_error("总结服务返回了无效的响应结构"))
}

const MISSING_TEXT: &str = "总结响应缺少有效的文字内容";
const INCOMPLETE: &str = "总结输出不完整，本次未更新总结进度。";
const UNFINISHED: &str = "总结未正常完成，本次未更新总结进度。";

pub fn text_blocks(blocks: &Value, allowed_types: &[&str]) -> Result<String> {
    let blocks = blocks
        .as_array()
        .ok_or_else(|| summary_error(MISSING_TEXT))?;
    let mut parts = Vec::new();
    for block in blocks {
        let block = object_response(block)?;
        let kind = block.get("type").map_or(Some("text"), Value::as_str);
        if kind == Some("refusal") {
            return Err(summary_error(
                "总结服务拒绝了本次请求，本次未更新总结进度。",
            ));
        }
        if kind.is_some_and(|kind| allowed_types.contains(&kind)) {
            let text = block
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| summary_error("总结响应的文字内容无效"))?;
            parts.push(text);
        }
    }
    Ok(parts.join("\n"))
}

fn summary_error(message: &str) -> MeetingError {
    MeetingError::new("summary_error", message)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

enum Wire {
    ChatCompletions,
    Responses,
    Anthropic,
}

impl SummaryWireProtocol for Wire {
    fn endpoint(&self) -> &'static str {
        match self {
            Self::ChatCompletions => "/chat/completions",
            Self::Responses => "/responses",
            Self::Anthropic => "/messages",
        }
    }

    fn headers(&self, api_key: &str) -> Headers {
        auth_headers(
            if matches!(self, Self::Anthropic) {
                "anthropic"
            } else {
                "chat_completions"
            },
            api_key,
        )
    }

    fn body(&self, model: &str, system_prompt: &str, content: &str) -> Value {
        match self {
            Self::ChatCompletions => json!({
                "model": model, "stream": false, "max_tokens": 4096,
                "messages": [
                    {"role": "system", "content": system_prompt},
                    {"role": "user", "content": content},
                ],
            }),
            Self::Responses => json!({
                "model": model, "stream": false, "store": false, "max_output_tokens": 4096,
                "instructions": system_prompt,
                "input": [{"role": "user", "content": [{"type": "input_text", "text": content}]}],
            }),
            Self::Anthropic => json!({
                "model": model, "stream": false, "max_tokens": 4096, "system": system_prompt,
                "messages": [{"role": "user", "content": content}],
            }),
        }
    }

    fn conversation_body(
        &self,
        model: &str,
        system_prompt: &str,
        messages: &[ChatMessageInput],
        reasoning_effort: &str,
    ) -> Value {
        let mut body = self.body(model, system_prompt, "");
        match self {
            Self::ChatCompletions => {
                let items = body["messages"]
                    .as_array_mut()
                    .expect("summary messages array");
                items.pop();
                items.extend(messages.iter().map(|message| json!(message)));
                if reasoning_effort != "default" {
                    body["reasoning_effort"] = json!(reasoning_effort);
                }
            }
            Self::Responses => {
                body["input"] = json!(messages);
                if reasoning_effort != "default" {
                    body["reasoning"] = json!({"effort": reasoning_effort});
                }
            }
            Self::Anthropic => {
                body["messages"] = json!(messages);
                match reasoning_effort {
                    "none" => body["thinking"] = json!({"type": "disabled"}),
                    "default" => (),
                    effort => body["output_config"] = json!({"effort": effort}),
                }
            }
        }
        body
    }

    fn extract(&self, payload: &Value) -> Result<Option<String>> {
        let response = object_response(payload)?;
        match self {
            Self::ChatCompletions => extract_chat(response),
            Self::Responses => extract_responses(response).map(Some),
            Self::Anthropic => extract_anthropic(response).map(Some),
        }
    }
}

fn extract_chat(response: &Map<String, Value>) -> Result<Option<String>> {
    let first = response
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| summary_error(MISSING_TEXT))?;
    let choice = object_response(first)?;
    match choice.get("finish_reason").unwrap_or(&Value::Null) {
        Value::Null => (),
        Value::String(reason) if reason == "stop" => (),
        Value::String(reason) if reason == "length" => {
            return Err(summary_error(
                "总结输出达到长度限制，本次未更新进度，请缩短总结间隔后重试。",
            ));
        }
        _ => return Err(summary_error(UNFINISHED)),
    }
    let message = object_response(choice.get("message").unwrap_or(&Value::Null))?;
    if ["refusal", "tool_calls"]
        .iter()
        .any(|key| message.get(*key).is_some_and(truthy))
    {
        return Err(summary_error("总结未返回完整正文，本次未更新总结进度。"));
    }
    match message.get("content") {
        Some(content @ Value::Array(_)) => text_blocks(content, &["text"]).map(Some),
        Some(Value::String(content)) => Ok(Some(content.clone())),
        _ => Ok(None),
    }
}

fn extract_responses(response: &Map<String, Value>) -> Result<String> {
    let status = response.get("status").and_then(Value::as_str);
    if status == Some("incomplete") {
        return Err(summary_error(INCOMPLETE));
    }
    if status != Some("completed") || response.get("error").is_some_and(truthy) {
        return Err(summary_error(UNFINISHED));
    }
    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| summary_error(MISSING_TEXT))?;
    let mut parts = Vec::new();
    for item in output {
        let item = object_response(item)?;
        let kind = item.get("type").and_then(Value::as_str);
        if kind == Some("reasoning") {
            continue;
        }
        if kind != Some("message") || item.get("role").and_then(Value::as_str) != Some("assistant")
        {
            return Err(summary_error("总结返回了非正文内容，本次未更新总结进度。"));
        }
        if item
            .get("status")
            .is_some_and(|status| status.as_str() != Some("completed"))
        {
            return Err(summary_error(INCOMPLETE));
        }
        parts.push(text_blocks(
            item.get("content").unwrap_or(&Value::Null),
            &["output_text"],
        )?);
    }
    Ok(parts.join("\n"))
}

fn extract_anthropic(response: &Map<String, Value>) -> Result<String> {
    let reason = response.get("stop_reason").and_then(Value::as_str);
    if matches!(reason, Some("max_tokens" | "model_context_window_exceeded")) {
        return Err(summary_error(INCOMPLETE));
    }
    if response.get("type").and_then(Value::as_str) != Some("message")
        || !matches!(reason, Some("end_turn" | "stop_sequence"))
    {
        return Err(summary_error(UNFINISHED));
    }
    text_blocks(response.get("content").unwrap_or(&Value::Null), &["text"])
}

pub fn validate_api_url(url: &str) -> Result<()> {
    HttpUrl::parse(&normalize_url(url), false).map(|_| ())
}

pub(crate) fn endpoint_url(base: &str, endpoint: &str) -> Result<String> {
    let base = normalize_url(base);
    let url = HttpUrl::parse(&base, false)?;
    let path = url.path.trim_end_matches('/');
    let path = ["/chat/completions", "/responses", "/messages"]
        .iter()
        .find_map(|suffix| path.strip_suffix(suffix))
        .unwrap_or(path);
    let path = if path.is_empty() { "/v1" } else { path };
    let scheme = if url.secure { "https" } else { "http" };
    Ok(format!("{scheme}://{}{path}{endpoint}", url.authority))
}

pub(crate) fn validate_protocol(protocol: &str) -> Result<()> {
    summary_wire_protocol(protocol).map(|_| ())
}

pub(crate) fn request_headers(protocol: &str, api_key: &str) -> Headers {
    let mut headers = vec![
        ("User-Agent".into(), USER_AGENT.into()),
        ("Accept".into(), "application/json".into()),
    ];
    headers.extend(auth_headers(protocol, api_key));
    headers
}

fn auth_headers(protocol: &str, api_key: &str) -> Headers {
    if protocol == "anthropic" {
        vec![
            ("x-api-key".into(), api_key.into()),
            ("anthropic-version".into(), "2023-06-01".into()),
        ]
    } else {
        vec![("Authorization".into(), format!("Bearer {api_key}"))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_endpoint_normalization() {
        assert_eq!(
            normalize_url("\0https://example.com/path\0"),
            "https://example.com/path\0"
        );
        assert_eq!(
            normalize_url("https://example.com/path\u{001f}"),
            "https://example.com/path"
        );
        for (base, expected) in [
            (
                "https://api.example.com",
                "https://api.example.com/v1/responses",
            ),
            (
                "https://api.example.com/v1/",
                "https://api.example.com/v1/responses",
            ),
            (
                "https://api.example.com/proxy/v1/chat/completions",
                "https://api.example.com/proxy/v1/responses",
            ),
            (
                " https://API.Example:00443/proxy/messages///?# ",
                "https://API.Example:00443/proxy/responses",
            ),
            (
                "\u{0}HTTPS://[::1]:/v1\t/chat/completions",
                "https://[::1]:/v1/responses",
            ),
            (
                "http://[fe80::1%25Ethernet]/v1",
                "http://[fe80::1%25Ethernet]/v1/responses",
            ),
            ("http://host/a%2Fb//", "http://host/a%2Fb/responses"),
        ] {
            assert_eq!(endpoint_url(base, "/responses").unwrap(), expected);
        }
    }

    #[test]
    fn test_api_url_rejects_credentials_query_fragment_and_invalid_ports() {
        for base in [
            "file:///C:/test",
            "http:///proxy",
            concat!("https://u:", "p@host/v1"),
            "http://@host",
            "https://host/v1?token=x",
            "https://host/#fragment",
            "https://host:xx/?x",
        ] {
            assert_eq!(validate_api_url(base).unwrap_err().message, INVALID_URL);
        }
        for base in [
            "https://host:+80",
            "https://host:65536",
            "https://host:８０",
        ] {
            assert_eq!(validate_api_url(base).unwrap_err().message, INVALID_PORT);
        }
        assert_eq!(
            validate_api_url("http://[::1").unwrap_err().message,
            "Invalid IPv6 URL"
        );
        assert_eq!(
            validate_api_url("http://[192.0.2.1]").unwrap_err().message,
            "An IPv4 address cannot be in brackets"
        );
        assert_eq!(
            validate_api_url("http://[vG.host]").unwrap_err().message,
            "IPvFuture address is invalid"
        );
        assert_eq!(
            validate_api_url("https://host：80").unwrap_err().message,
            "netloc 'host：80' contains invalid characters under NFKC normalization"
        );
    }
}
