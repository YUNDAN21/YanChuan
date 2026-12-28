use lc_asr_core::Serializable;
use lc_asr_text::SubtitleCue;

#[test]
fn subtitle_cue_matches_python_to_dict_bytes() {
    let cue = SubtitleCue {
        start: 0,
        end: 2,
        text: "会议".into(),
        boundary: "end".into(),
    };
    let expected = include_bytes!("fixtures/subtitle_cue.json");
    assert_eq!(&serde_json::to_vec(&cue).unwrap(), expected);
    assert_eq!(
        serde_json::from_slice::<SubtitleCue>(expected).unwrap(),
        cue
    );
    assert_eq!(
        cue.to_dict(),
        serde_json::from_slice::<serde_json::Value>(expected).unwrap()
    );
}
