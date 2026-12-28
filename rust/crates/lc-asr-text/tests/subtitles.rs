use lc_asr_core::AsrError;
use lc_asr_text::SubtitleSplitter;
use lc_pycompat::strip;

#[test]
fn test_sentence_clause_boundaries_preserve_original_text_and_offsets() {
    let text = "今天先确认实时字幕的显示效果，再一起讨论下一步的会议记录功能。然后确定上线时间。";
    let cues = SubtitleSplitter::default().split(text, None, None).unwrap();
    assert_eq!(
        cues.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>(),
        [
            "今天先确认实时字幕的显示效果，",
            "再一起讨论下一步的会议记录功能。",
            "然后确定上线时间。"
        ]
    );
    assert_eq!(
        cues.iter().map(|cue| cue.text.as_str()).collect::<String>(),
        text
    );
    for cue in &cues {
        assert_eq!(
            text.chars()
                .skip(cue.start)
                .take(cue.end - cue.start)
                .collect::<String>(),
            cue.text
        );
    }
    assert_eq!(cues[0].boundary, "clause");
}

#[test]
fn test_width_limit_and_lossless_reconstruction_for_cjk_and_english() {
    for text in [
        "中文没有标点的长段也需要保留全部文字同时按照实际的显示宽度拆成更容易阅读的字幕",
        "字幕を短く整理します。そして、前の文章を読みやすく表示します。",
        "We should keep the original words, because subtitles need readable phrases.",
        "  Dr. Smith measured 3.14 seconds. Next, we checked the result.\n",
        "abcdefghijklmnopqrstuvwxyz0123456789",
    ] {
        let cues = SubtitleSplitter::default()
            .split(text, Some(15.0), Some(&count))
            .unwrap();
        assert_eq!(
            cues.iter().map(|cue| cue.text.as_str()).collect::<String>(),
            text
        );
        assert!(cues.iter().all(|cue| count(strip(&cue.text)) <= 15.0));
        assert!(cues.windows(2).all(|pair| pair[0].end == pair[1].start));
    }
}

#[test]
fn test_phrase_boundary_keeps_english_words_and_cjk_connectors() {
    let english = SubtitleSplitter::new(32)
        .unwrap()
        .split(
            "We prepare the subtitles because the previous sentence is too long",
            None,
            None,
        )
        .unwrap();
    assert_eq!(strip(&english[0].text), "We prepare the subtitles");
    assert_eq!(english[0].boundary, "phrase");
    let chinese = SubtitleSplitter::new(20)
        .unwrap()
        .split("今天先把字幕做好然后再一起处理会议记录", None, None)
        .unwrap();
    assert_eq!(chinese[0].text, "今天先把字幕做好");
    assert!(chinese[1].text.starts_with("然后"));
}

#[test]
fn test_small_sentences_always_stay_separate_and_decimal_is_not_sentence_end() {
    for (text, expected) in [
        ("第一句。第二句。", ["第一句。", "第二句。"]),
        (
            "Dr. Smith took 3.14 seconds. Done.",
            ["Dr. Smith took 3.14 seconds. ", "Done."],
        ),
        ("It is ².³ seconds. Done.", ["It is ².³ seconds. ", "Done."]),
    ] {
        let cues = SubtitleSplitter::default().split(text, None, None).unwrap();
        assert_eq!(
            cues.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn test_splitter_requires_valid_width() {
    let splitter = SubtitleSplitter::default();
    assert!(splitter.split("  ", None, None).unwrap().is_empty());
    for width in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        assert_eq!(
            splitter
                .split("hello", Some(width), Some(&count))
                .unwrap_err(),
            AsrError::new("invalid_options", "字幕可用宽度必须为有限正数。")
        );
    }
    for (width, measure) in [
        (Some(10.0), None),
        (None, Some(&count as &dyn Fn(&str) -> f64)),
    ] {
        assert_eq!(
            splitter.split("hello", width, measure).unwrap_err(),
            AsrError::new("invalid_options", "字幕宽度与测量函数须同时提供。")
        );
    }
    for max_units in [0, 3] {
        assert_eq!(
            SubtitleSplitter::new(max_units).err().unwrap(),
            AsrError::new("invalid_options", "字幕长度预算必须为不小于 4 的整数。")
        );
    }
    assert!(SubtitleSplitter::new(4).is_ok());
    assert_eq!(
        splitter.split("字", Some(0.5), Some(&count)).unwrap_err(),
        AsrError::new(
            "subtitle_width_too_small",
            "字幕可用宽度不足以容纳一个字符。"
        )
    );
}

#[test]
fn test_splitter_imports_and_runs_without_models_or_applications() {
    let cues = SubtitleSplitter::default()
        .split("First sentence. Second sentence.", None, None)
        .unwrap();
    assert_eq!(cues.len(), 2);
}

#[test]
fn connectors_and_abbreviations_match_python_ignorecase() {
    let splitter = SubtitleSplitter::new(32).unwrap();
    for connector in ["BECAUSE", "WHİLE", "ſo that"] {
        let text =
            format!("We prepare the subtitles {connector} the previous sentence is too long");
        let cues = splitter.split(&text, None, None).unwrap();
        assert_eq!(cues[0].text, "We prepare the subtitles ");
        assert_eq!(cues[0].boundary, "phrase");
    }
    let cues = SubtitleSplitter::default()
        .split("DR. Smith and Mſ. Jones agreed. Done.", None, None)
        .unwrap();
    assert_eq!(
        cues.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>(),
        ["DR. Smith and Mſ. Jones agreed. ", "Done."],
    );
}

fn count(value: &str) -> f64 {
    value.chars().count() as f64
}

#[test]
fn multidot_abbreviations_keep_internal_periods() {
    for text in ["Use e.g. fruit, i.e. apples.", "Try E.G. apples.", "Example i.e."] {
        let cues = SubtitleSplitter::default().split(text, None, None).unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, text);
    }
}
