mod common;

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Cancel, Engine, audio, finals, recognizer, stream};
use lc_asr_core::{
    AsrError, AudioChunks, AudioSource, EngineState, FileDecoder, FileProgress, LiveRecognizer,
    RecognitionEngine, Result, Segment, Sentence, SentenceGrouper, Serializable, StreamEvent,
    StreamEventKind, Window, WindowSegmenter,
};
use lc_asr_pipeline::{
    MIN_WINDOW_SECONDS, PCMStream, Recognizer, RecognizerOptions, StreamOptions,
};

fn collect(pcm: &[f32], packet_size: usize) -> Vec<StreamEvent> {
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let mut stream = api
        .create_stream(
            Some("zh"),
            "专业词",
            Some(StreamOptions {
                max_segment_seconds: 3.0,
                ..StreamOptions::default()
            }),
            None,
            None,
        )
        .unwrap();
    let mut events = Vec::new();
    for packet in pcm.chunks(packet_size) {
        events.extend(stream.feed(packet, true).unwrap());
        assert!(stream.buffered_seconds() <= 3.3);
    }
    events.extend(stream.finish().unwrap());
    assert_eq!(stream.buffered_seconds(), 0.0);
    assert_eq!(stream.duration_seconds(), pcm.len() as f64 / 16000.0);
    assert!(stream.finish().unwrap().is_empty());
    assert!(engine.calls.lock().unwrap().iter().all(|call| {
        call.audio.len() as f64 <= 3.11 * 16000.0
            && call.language.as_deref() == Some("Chinese")
            && call.context == "专业词"
    }));
    for (index, segment) in events
        .iter_mut()
        .filter_map(|event| event.segment.as_mut())
        .enumerate()
    {
        assert_eq!(segment.revision, index as u64 + 1);
        segment.inference_seconds = 0.0;
    }
    events
}

#[test]
fn test_arbitrary_pcm_packets_preserve_windows_and_exact_tail() {
    let mut pcm = vec![0.0; 3200];
    pcm.extend(std::iter::repeat_n(0.1, 120811));
    pcm.extend(std::iter::repeat_n(0.0, 17000));
    let expected = collect(&pcm, 1600);
    for packet_size in [1, 17, 511, 1599, 1600, 4097, 7493, 16000, 150000] {
        let events = collect(&pcm, packet_size);
        assert_eq!(events, expected, "packet length {packet_size}");
        let finals = finals(&events);
        assert!(finals.len() >= 3 && finals.iter().all(|segment| segment.final_));
        assert!(
            finals
                .windows(2)
                .all(|pair| pair[0].end_seconds <= pair[1].start_seconds)
        );
    }
}

#[test]
fn test_partial_revision_final_tail_and_sentence_are_separate_events() {
    let api = recognizer(Arc::new(Engine::default()));
    let mut stream = stream(&api);
    let first = stream.feed(&[0.1; 19200], true).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, StreamEventKind::Partial);
    let mut tail = stream.feed(&[0.1; 13811], true).unwrap();
    tail.extend(stream.finish().unwrap());
    let last_final = finals(&tail)[0];
    let first = first[0].segment.as_ref().unwrap();
    assert_eq!(last_final.id, first.id);
    assert!(last_final.revision > first.revision);
    assert!((last_final.end_seconds - 33011.0 / 16000.0).abs() < 0.0001);
    let last = tail.last().unwrap();
    assert_eq!(last.kind, StreamEventKind::Sentence);
    assert_eq!(last.sentence.as_ref().unwrap().segment_ids, [last_final.id]);
    assert_eq!(
        last.to_dict()["sentence"]["segment_ids"][0].as_u64(),
        Some(0)
    );
}

#[test]
fn energy_segmentation_finalizes_speech_before_a_short_silent_tail() {
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let mut stream = stream(&api);
    let mut events = stream.feed(&[0.1; 16000], true).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, StreamEventKind::Partial);
    events.extend(stream.feed(&[0.0; 11424], true).unwrap());
    events.extend(stream.finish().unwrap());

    let confirmed = finals(&events);
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].boundary, "pause");
    assert_eq!(confirmed[0].end_seconds, 1.2);
    let sentences: Vec<_> = events
        .iter()
        .filter_map(|event| event.sentence.as_ref())
        .collect();
    assert_eq!(sentences.len(), 1);
    assert_eq!(sentences[0].text, "完整句子。");
    assert_eq!(sentences[0].segment_ids, [confirmed[0].id]);
    assert_eq!(stream.duration_seconds(), 27424.0 / 16000.0);
    assert_eq!(stream.buffered_seconds(), 0.0);
    let calls = engine.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].audio.len(), 19200);
    assert!(calls[1].audio[16000..].iter().all(|sample| *sample == 0.0));
}

#[test]
fn test_shared_model_independent_stream_state_cancel_and_silence() {
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let mut left = api.create_stream(Some("zh"), "", None, None, None).unwrap();
    let mut right = api.create_stream(Some("en"), "", None, None, None).unwrap();
    assert!(!left.feed(&[0.1; 17000], true).unwrap().is_empty());
    assert!(!right.feed(&[0.2; 34000], true).unwrap().is_empty());
    left.cancel().unwrap();
    assert!(left.closed());
    assert_eq!(left.buffered_seconds(), 0.0);
    assert!(left.finish().unwrap().is_empty());
    assert_eq!(
        left.feed(&[0.0; 16000], true).unwrap_err(),
        AsrError::new("stream_closed", "增量会话已经结束。")
    );
    let result = right.finish().unwrap();
    assert_eq!(result.last().unwrap().kind, StreamEventKind::Sentence);
    assert_eq!(finals(&result)[0].end_seconds, 2.125);
    let mut silent = stream(&api);
    assert!(silent.feed(&[0.0; 32000], true).unwrap().is_empty());
    assert!(silent.finish().unwrap().is_empty());
    assert_eq!(engine.status().load_count, 1);
    assert_eq!(
        engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.language.as_deref().unwrap())
            .collect::<std::collections::BTreeSet<_>>(),
        ["Chinese", "English"].into()
    );
}

#[test]
fn test_long_pcm_is_bounded_and_does_not_retain_input_array() {
    let api = recognizer(Arc::new(Engine {
        text: "一句话。",
        keep_audio: false,
        ..Engine::default()
    }));
    let mut stream = stream(&api);
    let mut samples = vec![0.1; 16000];
    let mut final_count = 0;
    for _ in 0..180 {
        final_count += finals(&stream.feed(&samples, false).unwrap()).len();
        assert!(stream.buffered_seconds() <= 8.3);
        samples.fill(0.1);
    }
    assert!(final_count >= 20);
    assert_eq!(stream.duration_seconds(), 180.0);
    stream.finish().unwrap();
    assert_eq!(stream.buffered_seconds(), 0.0);
}

#[test]
fn test_invalid_input_and_reentrant_consumption_have_explicit_errors() {
    let api = recognizer(Arc::new(Engine::default()));
    let mut stream = stream(&api);
    for invalid in [[f32::NAN], [f32::INFINITY]] {
        assert_eq!(
            stream.feed(&invalid, true).unwrap_err().code,
            "invalid_audio"
        );
    }
    assert_eq!(stream.duration_seconds(), 0.0);
    assert!(!stream.closed());
    assert_eq!(
        stream.feed(&[0.1; 16000], true).unwrap()[0].kind,
        StreamEventKind::Partial
    );
    assert!(stream.feed(&[0.0; 100], true).unwrap().is_empty());
    stream.finish().unwrap();
}

#[test]
fn test_model_error_closes_only_affected_stream_and_releases_capacity() {
    for _ in 0..2 {
        let engine = Arc::new(Engine {
            model_failure: Some(1),
            ..Engine::default()
        });
        let api = Recognizer::new(
            engine.clone(),
            None,
            RecognizerOptions {
                max_inflight: 1,
                ..RecognizerOptions::default()
            },
        )
        .unwrap();
        let mut failed = stream(&api);
        let mut healthy = stream(&api);
        assert_eq!(
            failed.feed(&[0.1; 16000], true).unwrap_err().message,
            "model failed"
        );
        assert!(failed.closed());
        assert_eq!(failed.buffered_seconds(), 0.0);
        assert!(!healthy.feed(&[0.1; 16000], true).unwrap().is_empty());
        assert_eq!(engine.status().state, EngineState::Ready);
        healthy.cancel().unwrap();
    }
}

#[test]
fn test_file_api_progress_cancel_and_caller_owned_handle() {
    let engine = Arc::new(Engine::default());
    let api = Recognizer::new(
        engine.clone(),
        None,
        RecognizerOptions {
            chunk_seconds: 1.0,
            ..RecognizerOptions::default()
        },
    )
    .unwrap();
    // Mono 16 kHz PCM16 WAVE with a final 1,000 frames shorter than 0.1 s.
    let frames = 65000_u32;
    let data_bytes = frames * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1_u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&16000_u32.to_le_bytes());
    wav.extend_from_slice(&32000_u32.to_le_bytes()); // Bytes per second
    wav.extend_from_slice(&2_u16.to_le_bytes()); // Bytes per frame
    wav.extend_from_slice(&16_u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.extend((0..frames).flat_map(|_| 3276_i16.to_le_bytes()));
    let mut source = Cursor::new(wav.as_slice());
    let mut updates = Vec::<FileProgress>::new();
    let result = api
        .transcribe_file(
            AudioSource::Reader(&mut source),
            Some("zh"),
            "",
            Some(&mut |progress| {
                updates.push(progress);
                Ok(())
            }),
            None,
            None,
        )
        .unwrap();
    assert_eq!(result.chunks_completed, updates.len() as u64);
    assert_eq!(updates.len(), 4);
    assert_eq!(
        engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.audio.len())
            .collect::<Vec<_>>(),
        [16000, 16000, 16000, 17000]
    );
    assert_eq!(updates[0].segment, result.segments[0]);
    assert_eq!(updates.last().unwrap().processed_seconds, 65000.0 / 16000.0);
    assert!((result.recognition.duration_seconds - 65000.0 / 16000.0).abs() < 0.0001);
    assert_eq!(result.semantic_sections.len(), 1);
    assert_eq!(
        updates.last().unwrap().semantic_sections,
        result.semantic_sections
    );
    let cancel = Cancel::default();
    let count = engine.calls.lock().unwrap().len();
    let error = api
        .transcribe_file(
            AudioSource::Reader(&mut source),
            None,
            "",
            Some(&mut |_| {
                cancel.set();
                Ok(())
            }),
            Some(&cancel),
            None,
        )
        .unwrap_err();
    assert_eq!(
        error,
        AsrError::new("cancelled", "已取消识别，当前片段结束后停止。")
    );
    assert_eq!(engine.calls.lock().unwrap().len(), count + 1);
    assert_eq!(source.get_ref().len(), 44 + data_bytes as usize);
    assert!(api.recognize(&audio(16000, 0.0), None, "").unwrap().silent);
}

struct CustomSegmenter;
impl WindowSegmenter for CustomSegmenter {
    fn start(&self) -> Option<f64> {
        None
    }
    fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>> {
        Ok(vec![Window {
            boundary: "custom".into(),
            ..Window::new(99, offset, offset + samples.len() as f64 / 16000.0, true)
        }])
    }
    fn partial(&mut self, _: f64) -> Option<Window> {
        None
    }
    fn flush(&mut self, _: f64) -> Option<Window> {
        None
    }
}

struct CustomGrouper;
impl SentenceGrouper for CustomGrouper {
    fn add(&mut self, segment: Segment) -> Vec<Sentence> {
        vec![Sentence {
            id: 7,
            start_seconds: segment.start_seconds,
            end_seconds: segment.end_seconds,
            text: "自定义组合".into(),
            segment_ids: vec![segment.id],
            boundary: "custom".into(),
        }]
    }
    fn flush(&mut self) -> Vec<Sentence> {
        Vec::new()
    }
}

struct CustomDecoder;
impl FileDecoder for CustomDecoder {
    fn chunks<'a>(&'a self, source: AudioSource<'a>, chunk_seconds: f64) -> AudioChunks<'a> {
        assert!(matches!(source, AudioSource::Path(path) if path == Path::new("not-a-real-file")));
        let chunk = lc_asr_core::AudioChunk {
            start: 0.0,
            end: 1.0,
            audio: audio(16000, 0.1),
            boundary: "end".into(),
        };
        assert_eq!(chunk_seconds, 20.0);
        Box::new(std::iter::once(Ok(chunk)))
    }
}

#[test]
fn test_segmentation_grouping_and_file_decoder_are_replaceable() {
    let api = Recognizer::new(
        Arc::new(Engine::default()),
        Some(Arc::new(CustomDecoder)),
        RecognizerOptions::default(),
    )
    .unwrap();
    let mut stream = api
        .create_stream(
            None,
            "",
            None,
            Some(Box::new(CustomSegmenter)),
            Some(Box::new(CustomGrouper)),
        )
        .unwrap();
    let mut events = stream.feed(&[0.1; 1600], true).unwrap();
    events.extend(stream.finish().unwrap());
    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [StreamEventKind::Final, StreamEventKind::Sentence]
    );
    assert_eq!(events[0].segment.as_ref().unwrap().id, 99);
    assert_eq!(events[1].sentence.as_ref().unwrap().text, "自定义组合");
    let result = api
        .transcribe_file(
            AudioSource::Path(Path::new("not-a-real-file")),
            None,
            "",
            None,
            None,
            Some(&mut CustomGrouper),
        )
        .unwrap();
    assert_eq!(result.chunks_completed, 1);
    assert_eq!(result.semantic_sections[0].text, "自定义组合");
}

#[test]
fn test_closing_unconsumed_event_iterator_cancels_stream() {
    // Rust feed returns a complete batch. Fail after one successful inference
    // in that batch and check closure and discard at the same lifecycle point.
    struct CountFlush(Arc<AtomicUsize>);
    impl SentenceGrouper for CountFlush {
        fn add(&mut self, _: Segment) -> Vec<Sentence> {
            Vec::new()
        }
        fn flush(&mut self) -> Vec<Sentence> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Vec::new()
        }
    }

    let engine = Arc::new(Engine {
        model_failure: Some(2),
        ..Engine::default()
    });
    let api = recognizer(engine.clone());
    let flushed = Arc::new(AtomicUsize::new(0));
    let mut stream = api
        .create_stream(
            None,
            "",
            None,
            None,
            Some(Box::new(CountFlush(flushed.clone()))),
        )
        .unwrap();
    assert_eq!(
        stream.feed(&[0.1; 32000], true).unwrap_err().code,
        "inference_failed"
    );
    assert_eq!(engine.calls.lock().unwrap().len(), 2);
    assert_eq!(flushed.load(Ordering::Relaxed), 1);
    assert!(stream.closed());
    assert_eq!(stream.buffered_seconds(), 0.0);
    assert!(stream.finish().unwrap().is_empty());
}

#[test]
fn recognizer_constructor_rejects_invalid_options_with_python_messages() {
    let defaults = RecognizerOptions::default();
    let engine = Arc::new(Engine::default());
    let invalid = AsrError::new("invalid_options", "识别容量和分段时长必须为正数。");
    let too_short = AsrError::new("invalid_options", "文件识别窗口至少需要 0.1 秒。");
    let check = |options, expected: &AsrError| {
        let error = Recognizer::new(engine.clone(), None, options)
            .err()
            .unwrap();
        assert_eq!(&error, expected);
    };
    check(
        RecognizerOptions {
            max_inflight: 0,
            ..defaults
        },
        &invalid,
    );
    for seconds in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        check(
            RecognizerOptions {
                chunk_seconds: seconds,
                ..defaults
            },
            &invalid,
        );
        check(
            RecognizerOptions {
                semantic_seconds: seconds,
                ..defaults
            },
            &invalid,
        );
    }
    check(
        RecognizerOptions {
            chunk_seconds: 0.000001,
            ..defaults
        },
        &too_short,
    );
}

struct CloseTrackedSegmenter(Arc<AtomicUsize>);

impl WindowSegmenter for CloseTrackedSegmenter {
    fn start(&self) -> Option<f64> {
        None
    }
    fn feed(&mut self, _: &[f32], _: f64) -> Result<Vec<Window>> {
        Ok(Vec::new())
    }
    fn partial(&mut self, _: f64) -> Option<Window> {
        None
    }
    fn flush(&mut self, _: f64) -> Option<Window> {
        None
    }
    fn close(&mut self) -> Result<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[test]
fn stream_constructors_close_the_supplied_segmenter_before_returning_errors() {
    let api = Arc::new(recognizer(Arc::new(Engine::default())));
    let closes = Arc::new(AtomicUsize::new(0));
    let segmenter =
        || Some(Box::new(CloseTrackedSegmenter(closes.clone())) as Box<dyn WindowSegmenter>);
    let invalid = StreamOptions {
        semantic_seconds: f64::NAN,
        ..StreamOptions::default()
    };
    let bad_language = AsrError::new(
        "unsupported_language",
        "language 必须是 auto、zh、ja 或 en。",
    );
    assert_eq!(
        PCMStream::new(api.as_ref(), Some("bad"), "", invalid, segmenter(), None)
            .err()
            .unwrap(),
        bad_language
    );
    assert_eq!(closes.load(Ordering::Relaxed), 1);
    assert_eq!(
        PCMStream::from_shared(api.clone(), None, "", invalid, segmenter(), None)
            .err()
            .unwrap(),
        AsrError::new("invalid_options", "分段参数必须是有限正数。")
    );
    assert_eq!(closes.load(Ordering::Relaxed), 2);
    let live: &dyn LiveRecognizer = api.as_ref();
    assert_eq!(
        live.create_stream(Some("bad"), segmenter().unwrap())
            .err()
            .unwrap(),
        bad_language
    );
    assert_eq!(closes.load(Ordering::Relaxed), 3);
}

#[test]
fn dropping_an_open_pcm_stream_closes_the_segmenter() {
    let api = recognizer(Arc::new(Engine::default()));
    let closes = Arc::new(AtomicUsize::new(0));
    {
        let mut stream = api
            .create_stream(
                None,
                "",
                None,
                Some(Box::new(CloseTrackedSegmenter(closes.clone()))),
                None,
            )
            .unwrap();
        stream.feed(&[0.1; 400], false).unwrap();
        assert_eq!(stream.buffered_seconds(), 0.025);
        assert_eq!(closes.load(Ordering::Relaxed), 0);
        assert!(!stream.closed());
    }
    assert_eq!(closes.load(Ordering::Relaxed), 1);
}

#[test]
fn shared_window_recognizer_observes_accepted_windows_before_inference() {
    struct Windows;
    impl WindowSegmenter for Windows {
        fn start(&self) -> Option<f64> {
            None
        }
        fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>> {
            Ok(vec![
                Window::new(0, offset, offset + MIN_WINDOW_SECONDS / 2.0, false),
                Window {
                    boundary: "custom".into(),
                    ..Window::new(0, offset, offset + samples.len() as f64 / 16000.0, true)
                },
            ])
        }
        fn partial(&mut self, _: f64) -> Option<Window> {
            None
        }
        fn flush(&mut self, _: f64) -> Option<Window> {
            None
        }
    }

    let engine = Arc::new(Engine::default());
    let api = Arc::new(recognizer(engine.clone()));
    let mut observed = Vec::new();
    let mut stream = PCMStream::from_shared(
        api.clone(),
        Some("en"),
        "context",
        StreamOptions::default(),
        Some(Box::new(Windows)),
        None,
    )
    .unwrap()
    .with_window_observer(|window, start, end, silent| {
        assert!(window.final_);
        assert_eq!(window.boundary, "custom");
        assert_eq!(engine.calls.lock().unwrap().len(), 0);
        observed.push((start, end, silent));
    });
    drop(api);
    assert_eq!(finals(&stream.feed(&[0.0; 1600], true).unwrap()).len(), 1);
    assert_eq!(finals(&stream.feed(&[0.1; 1600], true).unwrap()).len(), 1);
    stream.finish().unwrap();
    drop(stream);
    assert_eq!(observed, [(0, 1600, true), (1600, 3200, false)]);
    let calls = engine.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].language.as_deref(), Some("English"));
    assert_eq!(calls[0].context, "context");
}

#[test]
fn default_stream_options_inherit_semantic_seconds_through_live_recognizer() {
    let options = RecognizerOptions {
        semantic_seconds: 0.15,
        ..RecognizerOptions::default()
    };
    let api = Recognizer::new(
        Arc::new(Engine {
            text: "未完成",
            ..Engine::default()
        }),
        None,
        options,
    )
    .unwrap();
    assert_eq!(api.options(), &options);
    let live: &dyn LiveRecognizer = &api;
    let mut stream = live.create_stream(None, Box::new(CustomSegmenter)).unwrap();
    let first = stream.feed(&[0.1; 1600], false).unwrap();
    assert_eq!(first.len(), 1);
    let second = stream.feed(&[0.1; 1600], false).unwrap();
    assert_eq!(second.len(), 2);
    assert_eq!(
        second[1].sentence.as_ref().unwrap().boundary,
        "max_duration"
    );
    assert!(stream.finish().unwrap().is_empty());
    assert!(stream.closed());
}
