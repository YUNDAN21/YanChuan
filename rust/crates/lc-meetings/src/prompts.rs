use lc_pycompat::{JsonOptions, json_dumps};
use serde_json::json;

use crate::TranscriptEntry;

pub use crate::templates::SUMMARY_SYSTEM_PROMPT;

pub fn summary_input(title: &str, entries: &[TranscriptEntry], previous_summary: &str) -> String {
    const PREVIOUS_CONTEXT_CHARS: usize = 6_000;
    let start = previous_summary
        .char_indices()
        .rev()
        .nth(PREVIOUS_CONTEXT_CHARS - 1)
        .map_or(0, |(index, _)| index);
    let transcript: Vec<_> = entries.iter().map(TranscriptEntry::markdown).collect();
    let content = json!({
        "meeting_title": title,
        "previous_context": &previous_summary[start..],
        "new_transcript": transcript,
    });
    json_dumps(
        &content,
        JsonOptions {
            ensure_ascii: false,
            ..JsonOptions::default()
        },
    )
    .expect("summary input contains only JSON strings and arrays of strings")
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn summary_input_matches_python_fixture_bytes() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/step3/summary_prompts.json"))
                .unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 4);
        for case in cases {
            let entries: Vec<TranscriptEntry> =
                serde_json::from_value(case["entries"].clone()).unwrap();
            let actual = summary_input(
                case["title"].as_str().unwrap(),
                &entries,
                case["previous_summary"].as_str().unwrap(),
            );
            assert_eq!(
                actual.as_bytes(),
                case["content"].as_str().unwrap().as_bytes(),
                "{}",
                case["id"]
            );
        }
    }
}
