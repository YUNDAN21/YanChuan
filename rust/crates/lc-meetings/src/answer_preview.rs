use serde_json::Value;

pub fn answer_preview(source: &str, require_action: bool) -> String {
    let mut source = source.trim_start_matches(lc_pycompat::is_space);
    if source.starts_with("```") {
        let Some((header, body)) = source.split_once('\n') else {
            return String::new();
        };
        if !matches!(
            lc_pycompat::strip(header).to_ascii_lowercase().as_str(),
            "```" | "```json"
        ) {
            return String::new();
        }
        source = body.trim_start_matches(lc_pycompat::is_space);
    }
    let Some(mut remaining) = source.strip_prefix('{') else {
        return String::new();
    };
    let mut text = String::new();
    let mut action = false;
    loop {
        remaining = remaining.trim_start_matches(lc_pycompat::is_space);
        if !remaining.starts_with('"') {
            break;
        }
        let Some((key, rest)) = decode_value(remaining) else {
            break;
        };
        let Some(value) = rest
            .trim_start_matches(lc_pycompat::is_space)
            .strip_prefix(':')
        else {
            break;
        };
        let value = value.trim_start_matches(lc_pycompat::is_space);
        let rest = if key == "text" && value.starts_with('"') {
            let (decoded, rest) = partial_string(value);
            text = decoded;
            rest
        } else {
            let Some((item, rest)) = decode_value(value) else {
                break;
            };
            if key == "action" {
                action = item == "answer";
            }
            rest
        };
        let Some(next) = rest
            .trim_start_matches(lc_pycompat::is_space)
            .strip_prefix(',')
        else {
            break;
        };
        remaining = next;
    }
    if require_action && !action {
        String::new()
    } else {
        text
    }
}

fn decode_value(source: &str) -> Option<(Value, &str)> {
    let mut stream = serde_json::Deserializer::from_str(source).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    Some((value, &source[stream.byte_offset()..]))
}

fn partial_string(source: &str) -> (String, &str) {
    let mut remaining = &source[1..];
    let mut units = Vec::new();
    while let Some(c) = remaining.chars().next() {
        if c == '"' {
            remaining = &remaining[1..];
            break;
        }
        if c <= '\u{1f}' {
            break;
        }
        if c != '\\' {
            units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            remaining = &remaining[c.len_utf8()..];
            continue;
        }
        let Some(escape) = remaining.as_bytes().get(1).copied() else {
            break;
        };
        let unit = match escape {
            b'"' | b'\\' | b'/' => u16::from(escape),
            b'b' => 8,
            b'f' => 12,
            b'n' => 10,
            b'r' => 13,
            b't' => 9,
            b'u' => {
                let Some(hex) = remaining.get(2..6) else {
                    break;
                };
                if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    break;
                }
                let Ok(unit) = u16::from_str_radix(hex, 16) else {
                    break;
                };
                units.push(unit);
                remaining = &remaining[6..];
                continue;
            }
            _ => break,
        };
        units.push(unit);
        remaining = &remaining[2..];
    }
    (
        char::decode_utf16(units).filter_map(|c| c.ok()).collect(),
        remaining,
    )
}
