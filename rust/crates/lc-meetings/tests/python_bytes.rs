use lc_meetings::store::{MeetingMetadata, MeetingSummary, SummaryErrorEntry, TranscriptEntry};
use lc_meetings::{ApiProfile, PromptTemplate};
use lc_pycompat::{JsonOptions, json_dumps};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn assert_bytes<T: DeserializeOwned + Serialize>(fixtures: &Value, key: &str, indent: Option<i32>) {
    let expected = fixtures[key].as_str().unwrap();
    let dto: T = serde_json::from_str(expected).unwrap();
    let actual = json_dumps(
        &serde_json::to_value(dto).unwrap(),
        JsonOptions {
            ensure_ascii: false,
            indent,
            ..JsonOptions::default()
        },
    )
    .unwrap();
    let actual = if indent.is_some() && expected.contains("\r\n") {
        actual.replace('\n', "\r\n")
    } else {
        actual
    };
    assert_eq!(actual.as_bytes(), expected.as_bytes(), "{key}");
}

#[test]
fn meeting_dtos_match_python_bytes() {
    let fixtures = serde_json::from_str(include_str!("fixtures/python_bytes.json")).unwrap();
    assert_bytes::<MeetingMetadata>(&fixtures, "metadata", Some(2));
    assert_bytes::<TranscriptEntry>(&fixtures, "transcript", None);
    assert_bytes::<MeetingSummary>(&fixtures, "summary", None);
    assert_bytes::<SummaryErrorEntry>(&fixtures, "summary_error", None);
    assert_bytes::<ApiProfile>(&fixtures, "profile", None);
    assert_bytes::<PromptTemplate>(&fixtures, "template", None);
}
