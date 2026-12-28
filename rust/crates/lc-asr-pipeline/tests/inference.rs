mod common;

use std::io::Cursor;
use std::sync::Arc;

use common::{Engine, MemoryDecoder, audio};
use lc_asr_core::{
    AsrError, AudioData, AudioSource, EngineStatus, Recognition, RecognitionEngine, Result,
};
use lc_asr_pipeline::{Recognizer, RecognizerOptions};

struct FailingEngine(Engine);

impl RecognitionEngine for FailingEngine {
    fn status(&self) -> EngineStatus {
        self.0.status()
    }
    fn load(&self) -> Result<()> {
        self.0.load()
    }
    fn recognize(&self, _: &AudioData, _: Option<&str>, _: &str) -> Result<Recognition> {
        Err(AsrError::new("out_of_memory", "test GPU OOM"))
    }
}

#[test]
fn test_inference_failure_releases_capacity() {
    let service = Recognizer::new(
        Arc::new(FailingEngine(Engine::default())),
        None,
        RecognizerOptions {
            max_inflight: 1,
            ..RecognizerOptions::default()
        },
    )
    .unwrap();
    let window = audio(8000, 0.1);
    for _ in 0..2 {
        assert_eq!(
            service.recognize(&window, None, "").unwrap_err(),
            AsrError::new("out_of_memory", "test GPU OOM")
        );
    }
}

#[test]
fn test_prepare_file_and_live_window_share_model() {
    let engine = Arc::new(Engine {
        text: "测试识别文字",
        ..Engine::default()
    });
    let service = Recognizer::new(
        engine.clone(),
        Some(Arc::new(MemoryDecoder(vec![0.1; 8000]))),
        RecognizerOptions::default(),
    )
    .unwrap();
    service.prepare(None).unwrap();
    service.prepare(None).unwrap();
    {
        let calls = engine.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].audio, vec![0.0; 16000]);
        assert!(calls[0].language.is_none());
        assert!(calls[0].context.is_empty());
    }
    service.recognize(&audio(8000, 0.1), None, "").unwrap();
    service
        .transcribe_file(
            AudioSource::Reader(&mut Cursor::new(vec![0xf0])),
            None,
            "",
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!(engine.calls.lock().unwrap().len(), 3);
    assert_eq!(engine.status().load_count, 1);
}
