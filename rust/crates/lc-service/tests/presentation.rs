use lc_asr_core::{Segment, Sentence, StreamEvent, StreamEventKind};
use lc_service::SubtitleSplit;
use lc_service::presentation::{CaptionHistory, compact_lines, semantic_lines, split_subtitle};

fn segment(id: u64, start: f64, text: &str, revision: u64, final_: bool) -> StreamEvent {
    let mut segment = Segment::new(id, start, start + 2.0, text);
    segment.revision = revision;
    segment.final_ = final_;
    if final_ {
        segment.boundary = "max_duration".into();
    }
    StreamEvent {
        kind: if final_ {
            StreamEventKind::Final
        } else {
            StreamEventKind::Partial
        },
        segment: Some(segment),
        sentence: None,
    }
}

fn sentence(text: &str, segment_ids: Vec<u64>) -> StreamEvent {
    StreamEvent {
        kind: StreamEventKind::Sentence,
        segment: None,
        sentence: Some(Sentence {
            id: 0,
            start_seconds: 0.0,
            end_seconds: 2.0,
            text: text.into(),
            segment_ids,
            boundary: "semantic_endpoint".into(),
        }),
    }
}

fn measure(text: &str) -> f64 {
    text.chars().count() as f64
}

#[test]
fn test_revisions_replace_then_sentence_retires_segments_without_duplicates() {
    let mut history = CaptionHistory::new();
    for (revision, text) in [(1, "今天"), (2, "今天讨论字幕"), (1, "旧版本")] {
        history
            .apply(&segment(0, 0.0, text, revision, false))
            .unwrap();
    }
    assert_eq!(history.pending().unwrap().text, "今天讨论字幕");
    assert!(history.confirmed().is_empty());

    let event = sentence("今天讨论字幕。", vec![0]);
    let update = history
        .project(&[event.clone(), event, segment(0, 0.0, "迟到版本", 3, false)])
        .unwrap();
    assert!(update.pending.is_none());
    assert_eq!(update.confirmed.len(), 1);
    assert_eq!(update.confirmed[0].text, "今天讨论字幕。");
    assert!(history.project(&[]).unwrap().confirmed.is_empty());
}

#[test]
fn test_duration_fragments_join_until_the_semantic_sentence_arrives() {
    let mut history = CaptionHistory::new();
    let update = history
        .project(&[
            segment(1, 16.0, "keep this together", 0, false),
            segment(0, 0.0, "We should", 0, true),
        ])
        .unwrap();
    assert_eq!(update.pending.unwrap().text, "We should keep this together");
    history
        .apply(&sentence("We should keep this together.", vec![0, 1]))
        .unwrap();
    assert!(history.pending().is_none());
    assert_eq!(history.confirmed().len(), 1);
}

#[test]
fn test_restart_retains_history_without_colliding_ids() {
    let mut history = CaptionHistory::new();
    let event = sentence("こんにちは。", vec![0]);
    history.apply(&event).unwrap();
    history.begin_session();
    history.apply(&event).unwrap();
    assert_eq!(history.confirmed().len(), 2);
    assert_ne!(history.confirmed()[0].key, history.confirmed()[1].key);
}

#[test]
fn test_two_rows_follow_latest_text_without_removing_full_history() {
    let mut history = CaptionHistory::new();
    history
        .apply(&sentence(
            "这是完整的一段字幕。之后继续讨论下一项。",
            vec![0],
        ))
        .unwrap();
    let rows = compact_lines(&history, 10.0, &measure).unwrap();
    assert!(rows.concat().contains("下一项"));
    assert!(history.confirmed()[0].text.starts_with("这是完整"));
}

#[test]
fn test_wrap_prefers_clause_boundaries_and_preserves_english_words() {
    assert_eq!(
        semantic_lines("今天确认字幕，明天讨论翻译。", 10.0, &measure).unwrap()[0],
        "今天确认字幕，"
    );
    let rows = semantic_lines("Live captions stay on top while you work.", 20.0, &measure).unwrap();
    assert!(rows.iter().all(|row| row.chars().count() <= 20));
    assert_eq!(rows.join(" "), "Live captions stay on top while you work.");
    assert!(
        semantic_lines("字幕测试中，下一行。", 6.0, &measure)
            .unwrap()
            .iter()
            .all(|row| !row.starts_with(['，', '。', '！', '？', '、', '）', '」']))
    );
}

#[test]
fn test_wrap_preserves_long_identifiers_and_explicit_semantic_breaks() {
    assert_eq!(
        semantic_lines("abcdefghijklmnop", 5.0, &measure)
            .unwrap()
            .concat(),
        "abcdefghijklmnop"
    );
    assert_eq!(
        semantic_lines("第一句。\n第二句。", 40.0, &measure).unwrap(),
        ["第一句。", "第二句。"]
    );
}

#[test]
fn subtitle_request_uses_unicode_glyph_widths_and_default_width() {
    let mut request = SubtitleSplit {
        text: "字幕测试".into(),
        width: 20.0,
        glyph_widths: [('字', 6.0), ('幕', 6.0)].into(),
    };
    assert_eq!(split_subtitle(&request).unwrap(), ["字幕", "测", "试"]);
    request.width = 0.0;
    assert_eq!(split_subtitle(&request).unwrap(), ["字幕测试"]);
    request.width = f64::NAN;
    assert_eq!(
        split_subtitle(&request).unwrap_err().code,
        "invalid_options"
    );
}

#[test]
fn invalid_timing_cannot_poison_caption_history_or_emit_null_seconds() {
    let mut history = CaptionHistory::new();
    let error = history
        .project(&[segment(1, f64::NAN, "invalid", 0, false)])
        .unwrap_err();
    assert_eq!(error.message, "转写时间范围无效");
    assert!(history.pending().is_none());
}

#[test]
fn silent_final_windows_never_backdate_new_pending_audio() {
    let mut history = CaptionHistory::new();
    for n in 0..500 {
        history.apply(&segment(n, n as f64, " ", 2, true)).unwrap();
    }
    history
        .apply(&segment(10, 10., "迟到片段", 1, false))
        .unwrap();
    history
        .apply(&segment(500, 500., "有效文本", 1, false))
        .unwrap();
    let pending = history.pending().unwrap();
    assert_eq!(pending.text, "有效文本");
    assert_eq!(pending.start_seconds, 500.);
    assert_eq!(pending.key, "pending:1:500");
}
