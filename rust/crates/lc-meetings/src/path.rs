//! Python-compatible path strings for DTOs and JSON payloads.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::{Serializer, ser::Error};

/// Project a path without changing the path used for filesystem operations.
/// Returns None for paths that cannot be represented as UTF-8.
pub fn path_to_string(path: &Path) -> Option<Cow<'_, str>> {
    let text = path.to_str()?;
    #[cfg(windows)]
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
            return Some(Cow::Borrowed(rest));
        }
        if let Some(prefix) = rest.get(..4)
            && prefix.eq_ignore_ascii_case("UNC\\")
        {
            return Some(Cow::Owned(format!(r"\\{}", &rest[4..])));
        }
    }
    Some(Cow::Borrowed(text))
}

pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    let text = path_to_string(path)
        .ok_or_else(|| S::Error::custom("path contains invalid UTF-8 characters"))?;
    serializer.serialize_str(&text)
}

pub fn serialize_optional<S: Serializer>(
    path: &Option<PathBuf>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match path {
        Some(path) => serialize(path, serializer),
        None => serializer.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_empty_and_relative_paths() {
        for text in ["", "recording.wav", "会议/recording.wav"] {
            assert_eq!(path_to_string(Path::new(text)).as_deref(), Some(text));
        }
    }

    #[cfg(windows)]
    #[test]
    fn normalizes_windows_drive_and_unc_paths() {
        for (input, expected) in [
            (r"\\?\D:\会议\recording.wav", r"D:\会议\recording.wav"),
            (r"\\?\D:\", r"D:\"),
            (r"\\?\UNC\server\share\会议", r"\\server\share\会议"),
            (r"\\?\unc\server\share", r"\\server\share"),
            (r"\\server\share", r"\\server\share"),
            (
                r"\\?\Volume{00000000-0000-0000-0000-000000000000}\会议",
                r"\\?\Volume{00000000-0000-0000-0000-000000000000}\会议",
            ),
        ] {
            assert_eq!(path_to_string(Path::new(input)).as_deref(), Some(expected));
        }
    }
}
