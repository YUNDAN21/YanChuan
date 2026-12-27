//! Stream bounded ranges from the active meeting. Webviews cannot supply a path.
use crate::{AppState, bridge::Bridge};
use serde_json::json;
use tauri::{
    Manager,
    http::{Method, Request, Response, header},
};

const BLOCK: u64 = 128 * 1024;

pub fn register(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder.register_asynchronous_uri_scheme_protocol("recording", |ctx, req, responder| {
        if ctx.webview_label() != "main" {
            responder.respond(error(403));
            return;
        }
        let bridge = ctx.app_handle().state::<AppState>().bridge.clone();
        tauri::async_runtime::spawn(async move {
            let res = serve(&bridge, req).await.unwrap_or_else(|| error(404));
            responder.respond(res);
        });
    })
}

fn error(status: u16) -> Response<Vec<u8>> {
    Response::builder().status(status).body(Vec::new()).unwrap()
}

fn bounds(range: Option<&str>) -> Option<(u64, u64)> {
    let Some(range) = range else {
        return Some((0, BLOCK));
    };
    let (a, b) = range.strip_prefix("bytes=")?.split_once('-')?;
    let start: u64 = a.parse().ok()?;
    let len = if b.is_empty() {
        BLOCK
    } else {
        b.parse::<u64>()
            .ok()?
            .checked_sub(start)?
            .saturating_add(1)
            .min(BLOCK)
    };
    Some((start, len))
}

async fn serve(bridge: &Bridge, req: Request<Vec<u8>>) -> Option<Response<Vec<u8>>> {
    let id = req.uri().path().strip_prefix('/')?;
    if id.is_empty()
        || id.len() > 96
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    let track = match req.uri().query() {
        None | Some("track=mix") => "mix",
        Some("track=microphone") => "microphone",
        Some("track=system") => "system",
        _ => return None,
    };
    let head = req.method() == Method::HEAD;
    if !head && req.method() != Method::GET {
        return Some(error(405));
    }
    let range = req.headers().get(header::RANGE);
    let Some((start, length)) = bounds(range.and_then(|s| s.to_str().ok())) else {
        return Some(error(416));
    };
    let chunk = bridge
        .call(
            "recordings.read",
            json!({
                "meeting_id":id,"track":track, "offset":start, "length":if head {0} else {length}
            }),
        )
        .await
        .ok()?;
    let size = chunk["size"].as_u64()?;
    let mut res = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, chunk["mime"].as_str()?)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff");
    if head {
        return res
            .header(header::CONTENT_LENGTH, size)
            .body(Vec::new())
            .ok();
    }
    if start >= size {
        return res
            .status(416)
            .header(header::CONTENT_RANGE, format!("bytes */{size}"))
            .body(Vec::new())
            .ok();
    }
    let bytes = chunk["bytes"].as_array()?;
    if bytes.len() as u64 != length.min(size - start) {
        return None;
    }
    let data: Vec<u8> = bytes
        .iter()
        .map(|v| u8::try_from(v.as_u64()?).ok())
        .collect::<Option<_>>()?;
    if range.is_some() || data.len() as u64 != size {
        res = res.status(206).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", start + data.len() as u64 - 1),
        );
    }
    res.header(header::CONTENT_LENGTH, data.len())
        .body(data)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_single_ranges() {
        assert_eq!(bounds(Some("bytes=0-")), Some((0, BLOCK)));
        assert_eq!(bounds(Some("bytes=12-12")), Some((12, 1)));
        assert_eq!(bounds(Some("bytes=40-99999999")), Some((40, BLOCK)));
        assert_eq!(bounds(Some("bytes=99-1")), None);
        assert_eq!(bounds(Some("bytes=1-2,5-7")), None);
    }
}
