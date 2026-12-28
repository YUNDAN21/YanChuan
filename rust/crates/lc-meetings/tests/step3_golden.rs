//! Verify fixture inventory, byte preservation, and distinct protocol contracts.

#[path = "support/golden.rs"]
mod golden;

use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

const JSON_FIXTURES: &[(&str, &str, usize)] = &[
    ("lc-meetings", "answer_preview.json", 8),
    ("lc-meetings", "chat_prompts.json", 3),
    ("lc-meetings", "codepoint_budgets.json", 15),
    ("lc-meetings", "compression.json", 2),
    ("lc-meetings", "http_requests.json", 45),
    ("lc-meetings", "local_agent.json", 8),
    ("lc-meetings", "meeting_agent.json", 4),
    ("lc-meetings", "reference.json", 3),
    ("lc-meetings", "summary_prompts.json", 4),
    ("lc-service", "note_titles.json", 2),
    ("lc-service", "translation.json", 12),
];
const TEXT_FIXTURES: &[(&str, &str, usize)] = &[
    ("lc-meetings", "unicode_nonprintable.txt", 713),
    ("lc-meetings", "unicode_scalars.txt", 6340),
    ("lc-meetings", "unicode_sequences.txt", 1044),
];
const REASONING_FIELDS: &[&str] = &["reasoning_effort", "reasoning", "thinking", "output_config"];

#[test]
fn golden_fixtures_load_with_expected_counts() {
    for &(crate_name, filename, count) in JSON_FIXTURES {
        let fixture = golden::load(crate_name, filename);
        assert_eq!(fixture["count"], count, "{filename}");
        assert!(
            !fixture["sources"].as_array().unwrap().is_empty(),
            "{filename}"
        );
        assert!(fixture["parameters"].is_object(), "{filename}");
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), count, "{filename}");
        let ids: HashSet<_> = cases
            .iter()
            .map(|case| case["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), count, "duplicate case id: {filename}");
    }
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/step3");
    for &(_, filename, count) in TEXT_FIXTURES {
        let text = fs::read_to_string(base.join(filename)).unwrap();
        assert!(text.lines().any(|line| line.starts_with("# Source: ")));
        assert!(text.lines().any(|line| line.starts_with("# Parameters: ")));
        assert!(text.lines().any(|line| line == format!("# Count: {count}")));
        assert_eq!(
            text.lines().filter(|line| !line.starts_with('#')).count(),
            count
        );
    }
}

#[test]
fn fixture_regeneration_compared_two_runs_byte_for_byte() {
    let record = golden::load("lc-meetings", "reproducibility.json");
    assert_eq!(record["runs"], 2);
    assert_eq!(record["comparison"], "byte_for_byte");
    assert_eq!(record["all_identical"], true);

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let files = record["files"].as_object().unwrap();
    assert_eq!(files.len(), JSON_FIXTURES.len() + TEXT_FIXTURES.len() + 1);
    for &(crate_name, filename, _) in JSON_FIXTURES.iter().chain(TEXT_FIXTURES) {
        let name = format!("rust/crates/{crate_name}/tests/fixtures/step3/{filename}");
        let size = fs::metadata(repo.join(&name)).unwrap().len();
        assert_eq!(files[&name], size, "{name}");
    }
    let unicode = "rust/crates/lc-meetings/src/unicode_data.rs";
    assert_eq!(
        files[unicode],
        fs::metadata(repo.join(unicode)).unwrap().len()
    );
}

fn body(case: &Value) -> Value {
    serde_json::from_str(case["request"]["body_json"].as_str().unwrap()).unwrap()
}

#[test]
fn summary_and_translation_bodies_exclude_reasoning_fields() {
    let http = golden::load("lc-meetings", "http_requests.json");
    let translation = golden::load("lc-service", "translation.json");
    for protocol in ["chat_completions", "responses", "anthropic"] {
        let summary = golden::case(&http, &format!("{protocol}-summary"));
        assert_eq!(summary["method"], "body");
        assert_eq!(summary["reasoning_effort"], "max");
        for case in [
            summary,
            golden::case(&translation, &format!("{protocol}-auto-zh")),
            golden::case(&translation, &format!("{protocol}-zh-en")),
            golden::case(&translation, &format!("{protocol}-English-ja")),
        ] {
            let payload = body(case);
            assert_eq!(payload["stream"], false);
            assert!(
                REASONING_FIELDS
                    .iter()
                    .all(|field| payload.get(field).is_none())
            );
        }
        let unchanged = golden::case(&translation, &format!("{protocol}-中文-zh"));
        assert!(unchanged["request"].is_null());
        assert_eq!(unchanged["result"], unchanged["text"]);
    }
}

#[test]
fn chat_and_compression_cover_each_protocol_and_effort() {
    let fixture = golden::load("lc-meetings", "http_requests.json");
    for protocol in ["chat_completions", "responses", "anthropic"] {
        for operation in ["chat", "compression"] {
            for effort in ["default", "none", "low", "medium", "high", "xhigh", "max"] {
                let case = golden::case(&fixture, &format!("{protocol}-{operation}-{effort}"));
                assert_eq!(case["method"], "conversation_body");
                assert_eq!(case["protocol"], protocol);
                assert_eq!(case["reasoning_effort"], effort);
                let payload = body(case);
                assert_eq!(payload["stream"], false);
                let field = match (protocol, effort) {
                    (_, "default") => None,
                    ("chat_completions", _) => {
                        assert_eq!(payload["reasoning_effort"], effort);
                        Some("reasoning_effort")
                    }
                    ("responses", _) => {
                        assert_eq!(payload["reasoning"]["effort"], effort);
                        Some("reasoning")
                    }
                    ("anthropic", "none") => {
                        assert_eq!(payload["thinking"]["type"], "disabled");
                        Some("thinking")
                    }
                    ("anthropic", _) => {
                        assert_eq!(payload["output_config"]["effort"], effort);
                        Some("output_config")
                    }
                    _ => unreachable!(),
                };
                for &key in REASONING_FIELDS {
                    assert_eq!(payload.get(key).is_some(), Some(key) == field);
                }
            }
        }
    }
}

#[test]
fn wire_strings_preserve_duration_types_and_surrogate_escapes() {
    let references = golden::load("lc-meetings", "reference.json");
    for (id, duration) in [("empty", "0"), ("entries", "20.0")] {
        let overview = golden::case(&references, id)["overview_json"]
            .as_str()
            .unwrap();
        let overview: Value = serde_json::from_str(overview).unwrap();
        assert_eq!(
            overview["duration_seconds"].as_number().unwrap().as_str(),
            duration
        );
    }
    let preview = golden::load("lc-meetings", "answer_preview.json");
    assert_eq!(
        golden::case(&preview, "lone-high-surrogate")["steps"][0]["delta"],
        r#"{"text":"前\ud83d"#
    );
    assert_eq!(
        golden::case(&preview, "split-surrogate-pair")["steps"][3]["preview"],
        "中💻"
    );
}

#[test]
fn local_agent_frames_are_complete_utf8_lines() {
    let agents = golden::load("lc-meetings", "local_agent.json");
    for case in agents["cases"].as_array().unwrap() {
        let frames = case["request_frames"].as_array().unwrap();
        for frame in frames {
            let line = frame.as_str().unwrap().strip_suffix('\n').unwrap();
            assert!(!line.contains('\n'));
            assert!(serde_json::from_str::<Value>(line).unwrap().is_object());
        }
        let first: Value = serde_json::from_str(frames[0].as_str().unwrap()).unwrap();
        if case["settings"]["agent"] == "codex" {
            assert_eq!(first["id"], 1);
            assert_eq!(first["method"], "initialize");
        } else {
            assert_eq!(first["event"], "user");
            assert_eq!(first["message"]["content"], case["wrapped_prompt"]);
        }
    }
}
