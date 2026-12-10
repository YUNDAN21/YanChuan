use std::{fmt::Write as _, fs::OpenOptions, io::Write as _, sync::Mutex};
use tauri::{Manager, WebviewWindow};

static WRITER: Mutex<()> = Mutex::new(());

#[tauri::command]
pub fn ui_diagnostic(window: WebviewWindow, kind: String, stack: String) -> Result<(), String> {
    crate::require_app_window(window.label())?;
    let Some(path) = std::env::var_os("YANCHUAN_UI_DIAGNOSTIC").filter(|path| !path.is_empty())
    else {
        return Ok(());
    };
    let _writer = WRITER.lock().unwrap();
    let error = || "无法写入前端诊断日志。".to_owned();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|_| error())?;
    let assets = window.app_handle().asset_resolver();
    let entry = diagnostic_entry(&kind, &stack, |name| {
        assets.iter().any(|(asset, _)| asset == name)
    });
    file.write_all(entry.as_bytes()).map_err(|_| error())
}

fn diagnostic_entry(kind: &str, stack: &str, contains_asset: impl Fn(&str) -> bool) -> String {
    let kind = match kind {
        "Error" | "TypeError" | "RangeError" | "ReferenceError" | "SyntaxError" | "URIError"
        | "EvalError" | "AggregateError" | "DOMException" => kind,
        _ => "UnknownError",
    };
    let mut entry = format!("{kind}\n");
    for (asset, line, column) in stack
        .lines()
        .filter_map(parse_frame)
        .filter(|(asset, _, _)| contains_asset(asset))
        .take(32)
    {
        writeln!(entry, "{asset}:{line}:{column}").unwrap();
    }
    entry
}

fn parse_frame(frame: &str) -> Option<(&str, u32, u32)> {
    let (location, column) = frame.rsplit_once(':')?;
    let (asset, line) = location.rsplit_once(':')?;
    let name = asset.strip_prefix("/assets/")?;
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        || extension != "js"
        || !line.bytes().all(|byte| byte.is_ascii_digit())
        || !column.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((asset, line.parse().ok()?, column.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_contains_only_exception_type_and_source_locations() {
        assert_eq!(
            diagnostic_entry(
                "TypeError",
                "message\n/assets/index-Abc.js:01:02\n/assets/invented.js:1:2\nhttps://example.com/example.js:2:1\n/src/App.tsx:3:4\n/assets/index-Abc.js?payload:3:4\n/assets/index-Abc.js:+1:2",
                |asset| asset == "/assets/index-Abc.js",
            ),
            "TypeError\n/assets/index-Abc.js:1:2\n"
        );
        assert_eq!(
            diagnostic_entry("Error\nmessage", "", |_| false),
            "UnknownError\n"
        );
    }
}
