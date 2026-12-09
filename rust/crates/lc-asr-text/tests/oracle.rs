use lc_asr_core::{Segment, SentenceGrouper, Serializable};
use lc_asr_text::{SemanticGrouper, SubtitleSplitter};
use serde_json::{Value, from_str};

const COMPLETE: &str = include_str!("../../../testdata/text/semantic_complete.json");
const SEQUENCES: &str = include_str!("../../../testdata/text/semantic_sequences.json");
const SUBTITLES: &str = include_str!("../../../testdata/text/subtitle_splitter.json");

#[test]
fn oracle_semantic_complete() {
    let cases: Value = from_str(COMPLETE).expect("valid oracle JSON");
    for row in cases.as_array().unwrap() {
        let text = row["text"].as_str().unwrap();
        assert_eq!(
            SemanticGrouper::complete(text),
            row["complete"].as_bool().unwrap(),
            "{text:?}"
        );
    }
}

#[test]
fn oracle_semantic_sequences() {
    let cases: Value = from_str(SEQUENCES).expect("valid oracle JSON");
    for case in cases.as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut grouper = SemanticGrouper::new(case["max_seconds"].as_f64().unwrap());
        let segments = case["segments"].as_array().unwrap();
        let after_add = case["after_add"].as_array().unwrap();
        assert_eq!(segments.len(), after_add.len(), "{name}");
        for (index, row) in segments.iter().enumerate() {
            let segment = Segment {
                id: row["id"].as_u64().unwrap(),
                start_seconds: row["start_seconds"].as_f64().unwrap(),
                end_seconds: row["end_seconds"].as_f64().unwrap(),
                text: row["text"].as_str().unwrap().into(),
                language: row["language"].as_str().unwrap().into(),
                final_: row["final"].as_bool().unwrap(),
                boundary: row["boundary"].as_str().unwrap().into(),
                revision: row["revision"].as_u64().unwrap(),
                inference_seconds: row["inference_seconds"].as_f64().unwrap(),
            };
            let actual = grouper.add(segment);
            assert_eq!(
                actual.iter().map(Serializable::to_dict).collect::<Vec<_>>(),
                *after_add[index].as_array().unwrap(),
                "{name} after add {index}"
            );
        }
        assert_eq!(
            grouper
                .flush()
                .iter()
                .map(Serializable::to_dict)
                .collect::<Vec<_>>(),
            *case["after_flush"].as_array().unwrap(),
            "{name} after flush"
        );
    }
}

#[test]
fn oracle_subtitle_splitter() {
    let cases: Value = from_str(SUBTITLES).expect("valid oracle JSON");
    for case in cases.as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let outcome = SubtitleSplitter::new(case["max_units"].as_u64().unwrap() as usize).and_then(
            |splitter| {
                let measure = |value: &str| value.chars().count() as f64;
                let measure = case["measure"].as_str().map(|name| {
                    assert_eq!(name, "unicode_codepoint_count");
                    &measure as &dyn Fn(&str) -> f64
                });
                splitter.split(
                    case["text"].as_str().unwrap(),
                    case["max_width"].as_f64(),
                    measure,
                )
            },
        );
        assert_eq!(
            outcome.is_ok(),
            case["ok"].as_bool().unwrap(),
            "{name}: {outcome:?}"
        );
        match outcome {
            Ok(cues) => {
                let expected = case["cues"].as_array().unwrap();
                assert_eq!(cues.len(), expected.len(), "{name}: {cues:?}");
                for (index, (cue, row)) in cues.iter().zip(expected).enumerate() {
                    assert_eq!(
                        (cue.start, cue.end, cue.text.as_str(), cue.boundary.as_str()),
                        (
                            row["start"].as_u64().unwrap() as usize,
                            row["end"].as_u64().unwrap() as usize,
                            row["text"].as_str().unwrap(),
                            row["boundary"].as_str().unwrap()
                        ),
                        "{name} cue {index}"
                    );
                }
            }
            Err(error) => {
                assert_eq!(error.code, case["error_code"].as_str().unwrap(), "{name}");
                assert_eq!(
                    error.message,
                    case["error_message"].as_str().unwrap(),
                    "{name}"
                );
            }
        }
    }
}
