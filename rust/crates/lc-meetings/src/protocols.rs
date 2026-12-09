use std::net::{Ipv4Addr, Ipv6Addr};

use lc_pycompat::strip;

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
    if !matches!(protocol, "chat_completions" | "responses" | "anthropic") {
        return Err(MeetingError::request_failed("不支持的总结 API 协议"));
    }
    Ok(())
}

pub(crate) fn request_headers(protocol: &str, api_key: &str) -> Headers {
    let mut headers = vec![
        ("User-Agent".into(), USER_AGENT.into()),
        ("Accept".into(), "application/json".into()),
    ];
    if protocol == "anthropic" {
        headers.push(("x-api-key".into(), api_key.into()));
        headers.push(("anthropic-version".into(), "2023-06-01".into()));
    } else {
        headers.push(("Authorization".into(), format!("Bearer {api_key}")));
    }
    headers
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
