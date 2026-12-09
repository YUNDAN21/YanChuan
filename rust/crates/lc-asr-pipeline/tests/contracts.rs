mod common;

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use common::{Cancel, Engine, MemoryDecoder, audio, recognizer, stream};
use lc_asr_audio_file::AudioDecoder;
use lc_asr_core::{
    AsrError, AudioChunk, AudioChunks, AudioData, AudioSource, EngineState, EngineStatus,
    FileDecoder, Recognition, RecognitionEngine, Result, StreamEventKind,
};
use lc_asr_pipeline::{Recognizer, RecognizerOptions, StreamOptions};

fn unused() -> AudioSource<'static> {
    AudioSource::Path(Path::new("unused"))
}

#[test]
fn test_language_and_context_contract_across_all_three_apis() {
    for (hint, expected) in [
        ("zh", Some("Chinese")),
        ("ja", Some("Japanese")),
        ("en", Some("English")),
        ("auto", None),
    ] {
        let engine = Arc::new(Engine {
            text: "这是识别结果。",
            ..Engine::default()
        });
        let api = Recognizer::new(
            engine.clone(),
            Some(Arc::new(MemoryDecoder(vec![0.1; 16000]))),
            RecognizerOptions::default(),
        )
        .unwrap();
        let input = audio(17000, 0.1);
        let window = api.recognize(&input, Some(hint), "术语").unwrap();
        let file = api
            .transcribe_file(unused(), Some(hint), "术语", None, None, None)
            .unwrap();
        let mut stream = api
            .create_stream(Some(hint), "术语", None, None, None)
            .unwrap();
        let mut events = stream.feed(input.samples(), true).unwrap();
        events.extend(stream.finish().unwrap());
        assert!(!window.text.is_empty() && !file.recognition.text.is_empty());
        assert!(
            events
                .iter()
                .any(|event| event.kind == StreamEventKind::Sentence)
        );
        assert!(
            engine
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|call| call.language.as_deref() == expected && call.context == "术语")
        );
        assert_eq!(
            window.language_mode,
            if expected.is_none() { "auto" } else { "hint" }
        );
        assert_eq!(api.status().load_count, 1);
    }
}

#[test]
fn test_bad_language_never_loads_model_or_reads_file() {
    struct UnreachableDecoder;
    impl FileDecoder for UnreachableDecoder {
        fn chunks<'a>(&'a self, _: AudioSource<'a>, _: f64) -> AudioChunks<'a> {
            panic!("invalid language reached the decoder");
        }
    }
    let engine = Arc::new(Engine::default());
    let api = Recognizer::new(
        engine.clone(),
        Some(Arc::new(UnreachableDecoder)),
        RecognizerOptions::default(),
    )
    .unwrap();
    let results = [
        api.recognize(&audio(16000, 0.1), Some("bad"), "").err(),
        api.transcribe_file(unused(), Some("bad"), "", None, None, None)
            .err(),
        api.create_stream(Some("bad"), "", None, None, None).err(),
    ];
    for error in results {
        assert_eq!(error.unwrap().code, "unsupported_language");
    }
    assert_eq!(engine.status().state, EngineState::Unloaded);
    assert!(engine.calls.lock().unwrap().is_empty());
}

#[test]
fn test_invalid_file_contract_before_model_loading() {
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    for (payload, code, message) in [
        (b"".as_slice(), "empty_audio", "音频文件为空。"),
        (
            b"invalid".as_slice(),
            "invalid_audio",
            "无法解码音频，请提供有效的 WAV 或 FLAC。",
        ),
        (
            include_bytes!("../../../testdata/synthetic/short-50ms.wav.fixture").as_slice(),
            "audio_too_short",
            "音频至少需要 0.1 秒。",
        ),
    ] {
        let mut source = Cursor::new(payload);
        let error = api
            .transcribe_file(AudioSource::Reader(&mut source), None, "", None, None, None)
            .unwrap_err();
        assert_eq!(error, AsrError::new(code, message));
        assert_eq!(api.status().state, EngineState::Unloaded);
        assert_eq!(*source.get_ref(), payload);
    }
    assert!(engine.calls.lock().unwrap().is_empty());
}

#[test]
fn test_file_limits_silent_input_and_local_path() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/synthetic/silence-3s.wav.fixture");
    for (decoder, code, message) in [
        (
            AudioDecoder::new(Some(10), None),
            "upload_too_large",
            "音频文件超过上传大小限制。",
        ),
        (
            AudioDecoder::new(None, Some(0.5)),
            "audio_too_long",
            "音频时长超过配置上限。",
        ),
    ] {
        let api = Recognizer::new(
            Arc::new(Engine::default()),
            Some(Arc::new(decoder)),
            RecognizerOptions::default(),
        )
        .unwrap();
        let error = api
            .transcribe_file(AudioSource::Path(&path), None, "", None, None, None)
            .unwrap_err();
        assert_eq!(error, AsrError::new(code, message));
        assert_eq!(api.status().state, EngineState::Unloaded);
    }
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let result = api
        .transcribe_file(AudioSource::Path(&path), None, "", None, None, None)
        .unwrap();
    assert_eq!(result.recognition.duration_seconds, 3.0);
    assert!(result.recognition.silent && result.recognition.text.is_empty());
    assert!(engine.calls.lock().unwrap().is_empty());
    assert_eq!(api.status().state, EngineState::Unloaded);
}

#[test]
fn test_invalid_pcm_has_consistent_domain_errors() {
    let api = recognizer(Arc::new(Engine::default()));
    let mut stream = stream(&api);
    assert!(stream.feed(&[], true).unwrap().is_empty());
    for samples in [[f32::NAN], [f32::INFINITY], [f32::NEG_INFINITY]] {
        assert_eq!(
            stream.feed(&samples, true).unwrap_err().code,
            "invalid_audio"
        );
        assert_eq!(stream.duration_seconds(), 0.0);
        assert!(!stream.closed());
    }
}

#[test]
fn test_metadata_and_options_cannot_silently_corrupt_audio() {
    let api = recognizer(Arc::new(Engine::default()));
    let error = api
        .create_stream(
            None,
            "",
            Some(StreamOptions {
                max_segment_seconds: 0.01,
                ..StreamOptions::default()
            }),
            None,
            None,
        )
        .err()
        .unwrap();
    assert_eq!(
        error,
        AsrError::new("invalid_options", "流识别窗口至少需要 0.1 秒。")
    );
}

struct TrackedDecoder {
    decoding: Option<mpsc::Sender<()>>,
    dropped: Arc<AtomicBool>,
}

struct TrackedChunks<'a> {
    decoder: &'a TrackedDecoder,
    available: bool,
}

impl FileDecoder for TrackedDecoder {
    fn chunks<'a>(&'a self, _: AudioSource<'a>, _: f64) -> AudioChunks<'a> {
        Box::new(TrackedChunks {
            decoder: self,
            available: true,
        })
    }
}

impl Iterator for TrackedChunks<'_> {
    type Item = Result<AudioChunk>;
    fn next(&mut self) -> Option<Self::Item> {
        if !std::mem::take(&mut self.available) {
            return None;
        }
        if let Some(sender) = &self.decoder.decoding {
            sender.send(()).unwrap();
        }
        Some(Ok(AudioChunk {
            start: 0.0,
            end: 1.0,
            audio: audio(16000, 0.1),
            boundary: "end".into(),
        }))
    }
}

impl Drop for TrackedChunks<'_> {
    fn drop(&mut self) {
        self.decoder.dropped.store(true, Ordering::Release);
    }
}

#[test]
fn test_file_callback_failure_closes_decoder_and_releases_admission() {
    let dropped = Arc::new(AtomicBool::new(false));
    let decoder = TrackedDecoder {
        decoding: None,
        dropped: dropped.clone(),
    };
    let api = Recognizer::new(
        Arc::new(Engine::default()),
        Some(Arc::new(decoder)),
        RecognizerOptions {
            max_inflight: 1,
            ..RecognizerOptions::default()
        },
    )
    .unwrap();
    let failure = AsrError::new("callback_failed", "callback failed");
    let err = api
        .transcribe_file(
            unused(),
            None,
            "",
            Some(&mut |_| Err(failure.clone())),
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(err, failure);
    assert!(dropped.load(Ordering::Acquire));
    assert!(api.recognize(&audio(16000, 0.0), None, "").unwrap().silent);
}

struct BlockingEngine {
    engine: Engine,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl RecognitionEngine for BlockingEngine {
    fn status(&self) -> EngineStatus {
        self.engine.status()
    }
    fn load(&self) -> Result<()> {
        self.engine.load()
    }
    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<Recognition> {
        self.entered.send(()).unwrap();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        self.engine.recognize(audio, language, context)
    }
}

#[test]
fn test_capacity_and_cancel_while_waiting_for_model() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (decoding_tx, decoding_rx) = mpsc::channel();
    let dropped = Arc::new(AtomicBool::new(false));
    let engine = Arc::new(BlockingEngine {
        engine: Engine::default(),
        entered: entered_tx,
        release: Mutex::new(release_rx),
    });
    let decoder = TrackedDecoder {
        decoding: Some(decoding_tx),
        dropped: dropped.clone(),
    };
    let api = Recognizer::new(
        engine.clone(),
        Some(Arc::new(decoder)),
        RecognizerOptions::default(),
    )
    .unwrap();
    let voice = audio(16000, 0.1);
    let cancel = Cancel::default();
    thread::scope(|scope| {
        let first = scope.spawn(|| api.recognize(&voice, None, ""));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let second =
            scope.spawn(|| api.transcribe_file(unused(), None, "", None, Some(&cancel), None));
        decoding_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(api.status().state, EngineState::Ready);
        assert_eq!(
            api.recognize(&voice, None, "").unwrap_err().code,
            "server_busy"
        );
        cancel.set();
        release_tx.send(()).unwrap();
        assert!(!first.join().unwrap().unwrap().text.is_empty());
        assert_eq!(
            second.join().unwrap().unwrap_err(),
            AsrError::new("cancelled", "已取消识别。")
        );
    });
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(engine.engine.calls.lock().unwrap().len(), 1);
}

#[test]
fn test_no_partial_mode_and_empty_finish_still_finalize_every_sentence() {
    let api = recognizer(Arc::new(Engine::default()));
    let mut empty = stream(&api);
    assert!(empty.finish().unwrap().is_empty() && empty.closed());
    let mut stream = stream(&api);
    let mut events = stream.feed(&vec![0.1; 9 * 16000], false).unwrap();
    events.extend(stream.finish().unwrap());
    assert!(
        events
            .iter()
            .all(|event| event.kind != StreamEventKind::Partial)
    );
    assert_eq!(common::finals(&events).len(), 2);
    assert!(
        events
            .iter()
            .any(|event| event.kind == StreamEventKind::Sentence)
    );
    assert_eq!(stream.buffered_seconds(), 0.0);
    assert_eq!(stream.duration_seconds(), 9.0);
}

#[test]
fn default_file_decoder_transcribes_a_wav_fixture() {
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let mut reader = Cursor::new(include_bytes!(
        "../../../testdata/synthetic/silence-3s.wav.fixture"
    ));
    let result = api
        .transcribe_file(AudioSource::Reader(&mut reader), None, "", None, None, None)
        .unwrap();
    assert_eq!(result.chunks_completed, 1);
    assert_eq!(result.recognition.duration_seconds, 3.0);
    assert!(result.recognition.silent);
    assert!(engine.calls.lock().unwrap().is_empty());
}

#[test]
fn file_result_joins_sentences_and_uses_the_last_non_silent_language() {
    struct MultilingualEngine(Engine);
    impl RecognitionEngine for MultilingualEngine {
        fn status(&self) -> EngineStatus {
            self.0.status()
        }
        fn load(&self) -> Result<()> {
            self.0.load()
        }
        fn recognize(
            &self,
            audio: &AudioData,
            language: Option<&str>,
            context: &str,
        ) -> Result<Recognition> {
            self.0.recognize(audio, language, context)?;
            let (text, language) = match audio.samples()[0] {
                0.1 => ("第一句。", "Chinese"),
                0.2 => ("次の文。", "Japanese"),
                _ => panic!("only non-silent chunks should reach the engine"),
            };
            Ok(Recognition {
                text: text.into(),
                language: language.into(),
            })
        }
    }
    let engine = Arc::new(MultilingualEngine(Engine::default()));
    let api = Recognizer::new(
        engine.clone(),
        Some(Arc::new(MemoryDecoder(common::pcm(&[
            (1.0, 0.1),
            (1.0, 0.0),
            (1.0, 0.2),
            (1.0, 0.0),
        ])))),
        RecognizerOptions {
            chunk_seconds: 1.0,
            semantic_seconds: 1.0,
            ..RecognizerOptions::default()
        },
    )
    .unwrap();
    let result = api
        .transcribe_file(unused(), None, "", None, None, None)
        .unwrap();
    assert_eq!(result.chunks_completed, 4);
    assert_eq!(result.semantic_sections.len(), 2);
    assert_eq!(result.recognition.text, "第一句。\n次の文。");
    assert_eq!(result.recognition.language, "Japanese");
    assert!(!result.recognition.silent);
    assert_eq!(engine.0.calls.lock().unwrap().len(), 2);
}

#[test]
fn file_result_with_no_chunks_has_zero_rtf() {
    let api = Recognizer::new(
        Arc::new(Engine::default()),
        Some(Arc::new(MemoryDecoder(Vec::new()))),
        RecognizerOptions::default(),
    )
    .unwrap();
    let result = api
        .transcribe_file(unused(), None, "", None, None, None)
        .unwrap();
    assert_eq!(result.chunks_completed, 0);
    assert_eq!(result.recognition.duration_seconds, 0.0);
    assert_eq!(result.recognition.timing.rtf, 0.0);
    assert_eq!(result.recognition.language, "unknown");
    assert!(result.recognition.silent);
    assert!(result.recognition.text.is_empty());
}
