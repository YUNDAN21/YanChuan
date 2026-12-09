use std::sync::Mutex;

use lc_asr_core::{
    AsrError, AudioData, EngineState, EngineStatus, FileProgress, RecognitionResult, Segment,
    Sentence, Serializable, StartupEvent, StartupState, StartupTimer, StreamEvent, StreamEventKind,
    Timing, TranscriptionResult, normalize_language, validated_pcm,
};
use lc_pycompat::{JsonOptions, json_dumps};
use serde_json::Value;

#[test]
fn test_invalid_pcm_has_consistent_domain_errors() {
    let invalid = [
        &[][..],
        &[f32::NAN][..],
        &[f32::INFINITY][..],
        &[f32::NEG_INFINITY][..],
        &[0.0, f32::NAN][..],
    ];
    let expected = AsrError::new("invalid_audio", "输入必须是有效的 16 kHz 单声道浮点 PCM。");
    for samples in invalid {
        assert_eq!(AudioData::from_pcm16k(samples, None).unwrap_err(), expected);
        assert_eq!(validated_pcm(samples, false).unwrap_err(), expected);
        if !samples.is_empty() {
            assert_eq!(validated_pcm(samples, true).unwrap_err(), expected);
        }
    }
    assert_eq!(validated_pcm(&[], true).unwrap(), &[] as &[f32]);
    assert_eq!(validated_pcm(&[0.25, -0.5], false).unwrap(), &[0.25, -0.5]);
}

#[test]
fn test_metadata_and_options_cannot_silently_corrupt_audio() {
    let pcm = vec![1.0; 16_000];
    let invalid_duration =
        AsrError::new("invalid_audio", "音频必须为 16 kHz，时长须与采样帧数一致。");
    for duration in [0.0, -1.0, f64::NAN, f64::INFINITY, 2.0] {
        assert_eq!(
            AudioData::from_pcm16k(pcm.clone(), Some(duration)).unwrap_err(),
            invalid_duration
        );
    }
    assert_eq!(
        AudioData::new(pcm.clone(), 48_000, 1.0, false).unwrap_err(),
        invalid_duration
    );
    assert_eq!(
        AudioData::new(pcm.clone(), 16_000, 1.0, true).unwrap_err(),
        AsrError::new("invalid_audio", "静音标记与音频内容不一致。")
    );

    let tolerance = 1.0 / 16_000.0 + 1e-9;
    for direction in [-1.0, 1.0] {
        let duration = 1.0 + direction * (tolerance - 1e-12);
        let audio = AudioData::from_pcm16k(pcm.clone(), Some(duration)).unwrap();
        assert_eq!(audio.duration_seconds(), duration);
        assert_eq!(audio.sample_rate(), 16_000);
        assert!(!audio.is_silent());
        assert_eq!(audio.samples(), pcm);
        assert_eq!(
            AudioData::from_pcm16k(pcm.clone(), Some(1.0 + direction * (tolerance + 1e-12)))
                .unwrap_err(),
            invalid_duration
        );
    }

    let limit = 1e-7_f32;
    let silence = AudioData::from_pcm16k(vec![-limit, 0.0, limit], None).unwrap();
    assert!(silence.is_silent());
    assert_eq!(silence.duration_seconds(), 3.0 / 16_000.0);
    assert_eq!(silence.into_samples(), vec![-limit, 0.0, limit]);
    assert!(
        !AudioData::from_pcm16k(vec![-limit.next_up()], None)
            .unwrap()
            .is_silent()
    );
}

#[test]
fn normalize_language_matches_all_python_branches() {
    for value in [
        None,
        Some(""),
        Some(" \r\t\u{1c}\u{2003}\u{3000}"),
        Some(" \u{85}AuTO\u{2002}"),
    ] {
        assert_eq!(normalize_language(value).unwrap(), None);
    }
    for (value, language) in [
        ("zH", "Chinese"),
        ("\u{1f}JA", "Japanese"),
        (" en\u{3000}", "English"),
    ] {
        assert_eq!(normalize_language(Some(value)).unwrap(), Some(language));
    }
    for value in [
        "Chinese",
        "bad",
        "en-US",
        "ｊａ",
        "auto\u{200b}",
        "\u{feff}en",
    ] {
        assert_eq!(
            normalize_language(Some(value)).unwrap_err(),
            AsrError::new(
                "unsupported_language",
                "language 必须是 auto、zh、ja 或 en。"
            )
        );
    }
}

#[test]
fn engine_status_has_python_defaults() {
    let status = EngineStatus::new("engine");
    assert_eq!(status.model_id, "engine");
    assert_eq!(status.backend, "qwen3-ggml-vulkan");
    assert_eq!(status.state, EngineState::Unloaded);
    assert_eq!(status.load_count, 0);
    assert_eq!(status.load_seconds, 0.0);
    assert!(!status.supports_streaming);
    for field in [
        status.device,
        status.dtype,
        status.last_error,
        status.runtime_version,
        status.device_name,
    ] {
        assert_eq!(field, None);
    }
}

#[test]
fn to_dict_matches_python_keys_order_and_nested_values() {
    let fixtures: Value = serde_json::from_str(include_str!("fixtures/results.json")).unwrap();
    let segment = Segment {
        language: "Chinese".into(),
        boundary: "semantic_endpoint".into(),
        revision: 4,
        inference_seconds: 0.072,
        ..Segment::new(3, 0.125, 1.5, "第一段🙂")
    };
    let partial = Segment {
        language: "Japanese".into(),
        final_: false,
        boundary: "partial".into(),
        revision: 5,
        inference_seconds: 0.018,
        ..Segment::new(4, 1.5, 1.76, "続き")
    };
    let sentence = Sentence {
        id: 2,
        start_seconds: 0.125,
        end_seconds: 1.5,
        text: segment.text.clone(),
        segment_ids: vec![3],
        boundary: "semantic_endpoint".into(),
    };
    let timing = Timing {
        decode_seconds: 0.0,
        queue_seconds: 0.003,
        load_seconds: 0.2,
        inference_seconds: 0.072,
        total_seconds: 0.3,
        rtf: 0.12,
    };
    let recognition = RecognitionResult {
        text: segment.text.clone(),
        language: "Chinese".into(),
        language_mode: "hint".into(),
        duration_seconds: 1.375,
        silent: false,
        model: "engine".into(),
        backend: "ggml".into(),
        device: Some("cpu".into()),
        dtype: None,
        timing: timing.clone(),
        warnings: vec!["有提示".into()],
    };
    let transcription = TranscriptionResult {
        recognition: recognition.clone(),
        segments: vec![segment.clone()],
        semantic_sections: vec![sentence.clone()],
        chunks_completed: 1,
    };
    let file_progress = FileProgress {
        processed_seconds: 1.5,
        chunks_completed: 1,
        segment: segment.clone(),
        semantic_sections: vec![sentence.clone()],
    };
    let partial_event = StreamEvent {
        kind: StreamEventKind::Partial,
        segment: Some(partial),
        sentence: None,
    };
    let final_event = StreamEvent {
        kind: StreamEventKind::Final,
        segment: Some(segment.clone()),
        sentence: None,
    };
    let sentence_event = StreamEvent {
        kind: StreamEventKind::Sentence,
        segment: None,
        sentence: Some(sentence.clone()),
    };
    let startup = StartupEvent {
        stage: "recognizer_prepare".into(),
        state: StartupState::Completed,
        seconds: 0.0025,
    };
    let decoded: TranscriptionResult =
        serde_json::from_str(fixtures["transcription"].as_str().unwrap()).unwrap();
    assert_eq!(decoded, transcription);
    let options = JsonOptions {
        ensure_ascii: false,
        separators: Some((",", ":")),
        ..JsonOptions::default()
    };
    for (name, actual) in [
        ("timing", timing.to_dict()),
        ("recognition", recognition.to_dict()),
        ("segment", segment.to_dict()),
        ("sentence", sentence.to_dict()),
        ("transcription", transcription.to_dict()),
        ("file_progress", file_progress.to_dict()),
        ("partial", partial_event.to_dict()),
        ("final", final_event.to_dict()),
        ("sentence_event", sentence_event.to_dict()),
        ("startup", startup.to_dict()),
    ] {
        assert_eq!(
            json_dumps(&actual, options).unwrap(),
            fixtures[name].as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn startup_timer_reports_nested_success_and_failed_operations() {
    let events = Mutex::new(Vec::new());
    let observer = |event| events.lock().unwrap().push(event);
    let timer = StartupTimer::new(Some(&observer));
    let failure: Result<(), _> = timer.phase("outer", || {
        assert_eq!(timer.phase("inner", || Ok::<_, &str>(42)), Ok(42));
        Err("operation failed")
    });
    assert_eq!(failure, Err("operation failed"));
    timer.emit("warmup", StartupState::Reused, 0.03125);

    let events = events.into_inner().unwrap();
    let states: Vec<_> = events
        .iter()
        .map(|event| (event.stage.as_str(), event.state))
        .collect();
    assert_eq!(
        states,
        [
            ("outer", StartupState::Started),
            ("inner", StartupState::Started),
            ("inner", StartupState::Completed),
            ("outer", StartupState::Failed),
            ("warmup", StartupState::Reused),
        ]
    );
    assert_eq!(events[0].seconds, 0.0);
    assert!(events[3].seconds >= events[2].seconds);
    assert_eq!(events[4].seconds, 0.0312);
}

#[test]
fn startup_observer_failure_does_not_replace_operation_result() {
    let observer = |_| panic!("observer failed");
    let timer = StartupTimer::new(Some(&observer));
    assert_eq!(timer.phase("stage", || Ok::<_, &str>(42)), Ok(42));
    assert_eq!(
        timer.phase("stage", || Err::<(), _>("operation failed")),
        Err("operation failed")
    );
}
