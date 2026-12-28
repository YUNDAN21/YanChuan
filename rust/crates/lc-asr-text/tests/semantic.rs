use lc_asr_core::{Segment, SentenceGrouper};
use lc_asr_text::SemanticGrouper;

#[test]
fn test_semantic_group_waits_for_complete_sentence() {
    for (first, second) in [
        ("如果。", "明天下雨就取消。"),
        ("We stayed because.", "It was raining."),
        ("雨なので。", "出発を延期します。"),
    ] {
        let mut grouper = SemanticGrouper::default();
        let first = Segment {
            boundary: "pause".into(),
            ..Segment::new(0, 0.0, 3.0, first)
        };
        let second = Segment {
            boundary: "pause".into(),
            ..Segment::new(1, 3.2, 6.0, second)
        };
        assert!(grouper.add(first).is_empty());
        let result = grouper.add(second);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].segment_ids, [0, 1]);
        assert_eq!(result[0].boundary, "sentence_and_pause");
    }
}

#[test]
fn test_forced_recognition_windows_do_not_become_sentence_boundaries() {
    let mut grouper = SemanticGrouper::new(60.0);
    for index in 0..3 {
        let start = index as f64 * 20.0;
        let text = if index < 2 {
            "A partial sentence."
        } else {
            "The rest."
        };
        let result = grouper.add(Segment {
            boundary: "max_duration".into(),
            ..Segment::new(index, start, start + 20.0, text)
        });
        if index < 2 {
            assert!(result.is_empty());
        } else {
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].boundary, "max_duration");
            assert_eq!(result[0].segment_ids, [0, 1, 2]);
        }
    }
}
