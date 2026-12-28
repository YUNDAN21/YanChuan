use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lc_pycompat::strip;
use serde_json::Value;

use crate::http_transport::{
    API_RESPONSE_LIMIT, HttpCancellationScope, HttpClient, HttpRequest, HttpResponse,
    RedirectPolicy,
};
use crate::protocols::{endpoint_url, request_headers, validate_protocol};
use crate::unicode_data::CASEFOLD;
use crate::{MeetingError, Result};

const CONNECTION_FAILED: &str = "获取模型列表连接失败或超时，请检查地址后重试。";
const INVALID_JSON: &str = "模型列表响应不是有效 JSON。";
const PAGINATION_ERROR: &str = "模型列表分页信息无效，请手动填写模型。";

#[derive(Clone, PartialEq, Eq)]
pub struct ModelCatalogSettings {
    pub base_url: String,
    pub api_key: String,
    pub protocol: String,
}

/// The caller holds the same scope across all pages and may cancel it on exit.
pub fn list_api_models(
    http: &dyn HttpClient,
    settings: &ModelCatalogSettings,
    cancellation: &dyn HttpCancellationScope,
) -> Result<Vec<String>> {
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    if !settings
        .api_key
        .bytes()
        .all(|byte| (32..=126).contains(&byte))
    {
        return Err(MeetingError::request_failed(
            "API 密钥包含无效字符，请重新填写。",
        ));
    }
    let url = endpoint_url(&settings.base_url, "/models").map_err(|error| {
        if settings.api_key.is_empty() {
            error
        } else {
            MeetingError::new(
                error.code,
                error.message.replace(&settings.api_key, "[redacted]"),
            )
        }
    })?;
    validate_protocol(&settings.protocol)?;
    let headers = request_headers(&settings.protocol, &settings.api_key);
    let anthropic = settings.protocol == "anthropic";
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut models = BTreeSet::new();
    let mut cursors = BTreeSet::new();
    let mut cursor: Option<String> = None;

    for _ in 0..20 {
        let timeout = remaining(deadline, cancellation)?.min(Duration::from_secs(15));
        let page_url = match (anthropic, &cursor) {
            (true, Some(after)) => format!("{url}?limit=1000&after_id={}", form_value(after)),
            (true, None) => format!("{url}?limit=1000"),
            (false, Some(after)) => format!("{url}?after={}", form_value(after)),
            (false, None) => url.clone(),
        };
        let request = HttpRequest {
            method: "GET".into(),
            url: page_url,
            headers: headers.clone(),
            body: Vec::new(),
            connect_timeout: timeout,
            io_timeout: timeout,
            total_timeout: Some(timeout),
            redirects: RedirectPolicy::Never,
        };
        let transport_error = |code: &str| -> MeetingError {
            if code == "cancelled" {
                return cancelled();
            }
            remaining(deadline, cancellation)
                .err()
                .unwrap_or_else(|| MeetingError::request_failed(CONNECTION_FAILED))
        };
        let exchange = http
            .prepare(request)
            .map_err(|error| transport_error(&error.code))?;
        let handle = exchange.cancellation();
        cancellation.register_exchange(Arc::downgrade(&handle));
        let response = exchange
            .send()
            .map_err(|error| transport_error(&error.code))?;
        remaining(deadline, cancellation)?;
        if !(200..300).contains(&response.status) {
            return Err(status_error(&response));
        }
        let mut raw = Vec::new();
        let read = response
            .body
            .take(API_RESPONSE_LIMIT as u64 + 1)
            .read_to_end(&mut raw);
        drop(handle);
        read.map_err(|error| {
            let code = if error.kind() == io::ErrorKind::ConnectionAborted {
                "cancelled"
            } else {
                ""
            };
            transport_error(code)
        })?;
        remaining(deadline, cancellation)?;
        if raw.len() > API_RESPONSE_LIMIT {
            return Err(MeetingError::request_failed(
                "模型列表响应过大，请手动填写模型。",
            ));
        }
        let payload = parse_json(&raw).ok_or_else(|| MeetingError::request_failed(INVALID_JSON))?;
        let data = payload
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                MeetingError::request_failed("API 返回的模型列表格式不正确，可手动填写模型。")
            })?;
        for item in data {
            let identifier = item.get("id").and_then(Value::as_str).ok_or_else(|| {
                MeetingError::request_failed("API 返回的模型列表缺少有效模型 ID。")
            })?;
            let identifier = strip(identifier);
            if identifier.is_empty()
                || (!settings.api_key.is_empty() && identifier.contains(&settings.api_key))
            {
                return Err(MeetingError::request_failed("API 返回了无效的模型 ID。"));
            }
            models.insert(identifier.to_owned());
        }
        if payload.get("has_more") != Some(&Value::Bool(true)) {
            let mut models = models.into_iter().collect::<Vec<_>>();
            models.sort_by_cached_key(|id| casefold(id));
            if cancellation.is_cancelled() {
                return Err(cancelled());
            }
            return Ok(models);
        }
        let after = payload
            .get("last_id")
            .and_then(Value::as_str)
            .filter(|after| !after.is_empty())
            .ok_or_else(|| MeetingError::request_failed(PAGINATION_ERROR))?;
        if !cursors.insert(after.to_owned()) {
            return Err(MeetingError::request_failed(PAGINATION_ERROR));
        }
        cursor = Some(after.to_owned());
    }
    remaining(deadline, cancellation)?;
    Err(MeetingError::request_failed(
        "模型列表分页过多，请手动填写模型。",
    ))
}

fn cancelled() -> MeetingError {
    MeetingError::new("cancelled", "已取消获取模型列表。")
}

fn remaining(deadline: Instant, cancellation: &dyn HttpCancellationScope) -> Result<Duration> {
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(MeetingError::request_failed(
            "获取模型列表超时，请重试或手动填写模型。",
        ));
    }
    Ok(remaining)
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
        404 | 405 => "该 API 未提供模型列表接口，可手动填写模型",
        _ => "服务请求失败",
    };
    MeetingError::request_failed(format!(
        "获取模型列表：{detail}（HTTP {}）。",
        response.status
    ))
}

fn form_value(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b' ' => encoded.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'~' => {
                encoded.push(char::from(byte))
            }
            _ => write!(&mut encoded, "%{byte:02X}").expect("formatting into String"),
        }
    }
    encoded
}

fn casefold(id: &str) -> String {
    let mut key = String::with_capacity(id.len());
    for character in id.chars() {
        match CASEFOLD.binary_search_by_key(&character, |&(source, _)| source) {
            Ok(index) => key.push_str(CASEFOLD[index].1),
            Err(_) => key.push(character),
        }
    }
    key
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
    fn model_catalog_json_decodes_python_byte_encodings() {
        let input = r#"{"data":[{"id":"模型"}]}"#;
        let expected = serde_json::from_str::<Value>(input).unwrap();
        let mut utf8_bom = vec![0xef, 0xbb, 0xbf];
        utf8_bom.extend_from_slice(input.as_bytes());
        assert_eq!(parse_json(&utf8_bom), Some(expected.clone()));
        for big_endian in [true, false] {
            let mut utf16 = if big_endian {
                vec![0xfe, 0xff]
            } else {
                vec![0xff, 0xfe]
            };
            for unit in input.encode_utf16() {
                utf16.extend(if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            assert_eq!(parse_json(&utf16), Some(expected.clone()));
            assert_eq!(parse_json(&utf16[2..]), Some(expected.clone()));
            let mut utf32 = if big_endian {
                vec![0, 0, 0xfe, 0xff]
            } else {
                vec![0xff, 0xfe, 0, 0]
            };
            for unit in input.chars().map(u32::from) {
                utf32.extend(if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            assert_eq!(parse_json(&utf32), Some(expected.clone()));
            assert_eq!(parse_json(&utf32[4..]), Some(expected.clone()));
        }
    }
}
