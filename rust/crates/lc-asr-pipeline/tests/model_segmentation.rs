mod common;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{Engine, finals, pcm, recognizer};
use lc_asr_core::{
    EndpointDetector, Result, SpeechDetector, StreamEvent, StreamEventKind, Window, WindowSegmenter,
};
use lc_asr_segment::{EndpointOptions, ModelSegmenter};

struct Speech(Arc<AtomicUsize>);

impl SpeechDetector for Speech {
    fn frame_samples(&self) -> usize {
        512
    }
    fn probability(&mut self, pcm: &[f32]) -> Result<f64> {
        assert_eq!(pcm.len(), self.frame_samples());
        Ok(f64::from(pcm.iter().any(|sample| sample.abs() > 0.01)))
    }
    fn reset(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

struct Endpoints {
    context: usize,
    answers: Mutex<VecDeque<f64>>,
    calls: Mutex<Vec<Vec<f32>>>,
}

impl Endpoints {
    fn new(context: usize, answers: &[f64]) -> Self {
        Self {
            context,
            answers: Mutex::new(answers.iter().copied().collect()),
            calls: Mutex::default(),
        }
    }

    fn lengths(&self) -> Vec<usize> {
        self.calls.lock().unwrap().iter().map(Vec::len).collect()
    }
}

impl EndpointDetector for Endpoints {
    fn context_samples(&self) -> usize {
        self.context
    }
    fn probability(&self, pcm: &[f32]) -> Result<f64> {
        self.calls.lock().unwrap().push(pcm.to_vec());
        Ok(self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected endpoint probe"))
    }
}

struct ObservedSegmenter(Arc<Mutex<ModelSegmenter>>);

impl WindowSegmenter for ObservedSegmenter {
    fn start(&self) -> Option<f64> {
        self.0.lock().unwrap().start()
    }
    fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>> {
        self.0.lock().unwrap().feed(samples, offset)
    }
    fn partial(&mut self, end: f64) -> Option<Window> {
        self.0.lock().unwrap().partial(end)
    }
    fn flush(&mut self, end: f64) -> Option<Window> {
        self.0.lock().unwrap().flush(end)
    }
    fn lookback_seconds(&self) -> f64 {
        self.0.lock().unwrap().lookback_seconds()
    }
    fn close(&mut self) -> Result<()> {
        self.0.lock().unwrap().close()
    }
}

struct Detectors {
    segmenter: Arc<Mutex<ModelSegmenter>>,
    endpoints: Arc<Endpoints>,
    resets: Arc<AtomicUsize>,
}

impl Detectors {
    fn new(context: usize, answers: &[f64]) -> Self {
        let resets = Arc::new(AtomicUsize::new(0));
        let endpoints = Arc::new(Endpoints::new(context, answers));
        let segmenter = ModelSegmenter::new(
            Box::new(Speech(resets.clone())),
            endpoints.clone(),
            EndpointOptions::default(),
        )
        .unwrap();
        Self {
            segmenter: Arc::new(Mutex::new(segmenter)),
            endpoints,
            resets,
        }
    }

    fn segmenter(&self) -> Option<Box<dyn WindowSegmenter>> {
        Some(Box::new(ObservedSegmenter(self.segmenter.clone())))
    }
}

struct Run {
    events: Vec<StreamEvent>,
    engine: Arc<Engine>,
    detectors: Detectors,
    duration: f64,
}

fn run(pcm: &[f32], answers: &[f64], packet: usize) -> Run {
    let detectors = Detectors::new(128000, answers);
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let mut stream = api
        .create_stream(None, "", None, detectors.segmenter(), None)
        .unwrap();
    let mut events = Vec::new();
    for part in pcm.chunks(packet) {
        events.extend(stream.feed(part, true).unwrap());
        assert!(stream.buffered_seconds() <= EndpointOptions::default().max_segment_seconds + 0.3);
        assert!(detectors.segmenter.lock().unwrap().buffered_seconds() <= 8.04);
    }
    events.extend(stream.finish().unwrap());
    assert!(stream.finish().unwrap().is_empty());
    assert_eq!(stream.buffered_seconds(), 0.0);
    assert_eq!(detectors.segmenter.lock().unwrap().buffered_seconds(), 0.0);
    Run {
        events,
        engine,
        detectors,
        duration: stream.duration_seconds(),
    }
}

#[test]
fn test_rejected_pause_continues_same_segment_then_accepted_pause_finishes() {
    let samples = pcm(&[(1.0, 0.1), (0.8, 0.0), (1.0, 0.2), (0.8, 0.0), (0.5, 0.3)]);
    for packet in [17, 1599, 1600, 7493, 150000] {
        let run = run(&samples, &[0.1, 0.9], packet);
        let finals = finals(&run.events);
        assert_eq!(
            finals
                .iter()
                .map(|seg| seg.boundary.as_str())
                .collect::<Vec<_>>(),
            ["semantic_endpoint", "end"]
        );
        assert_eq!(finals[0].start_seconds, 0.0);
        assert!(finals[0].end_seconds > 2.8);
        assert_eq!(finals[1].id, 1);
        assert!(finals[1].start_seconds >= finals[0].end_seconds);
        assert_eq!(run.detectors.endpoints.lengths().len(), 2);
        let segmenter = run.detectors.segmenter.lock().unwrap();
        assert_eq!(segmenter.endpoint_calls(), 2);
        assert_eq!(segmenter.last_endpoint_probability(), Some(0.9));
        let partials = run
            .events
            .iter()
            .filter(|event| {
                event.kind == StreamEventKind::Partial && event.segment.as_ref().unwrap().id == 0
            })
            .count();
        assert!(partials >= 2);
        assert_eq!(run.detectors.resets.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn test_eight_seconds_does_not_start_another_segment() {
    let run = run(&pcm(&[(10.0, 0.1), (0.8, 0.0)]), &[0.9], 1600);
    let finals = finals(&run.events);
    assert_eq!(finals.len(), 1);
    assert_eq!(finals[0].boundary, "semantic_endpoint");
    assert!(finals[0].end_seconds > 10.0);
    assert!(
        run.engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.audio.len() > 8 * 16000)
    );
    assert_eq!(run.detectors.endpoints.lengths(), [8 * 16000]);
}

#[test]
fn test_maximum_duration_still_bounds_continuous_speech() {
    let run = run(&pcm(&[(35.0, 0.1)]), &[], 1600);
    let finals = finals(&run.events);
    assert_eq!(
        finals
            .iter()
            .map(|seg| seg.boundary.as_str())
            .collect::<Vec<_>>(),
        ["max_duration", "max_duration", "end"]
    );
    assert!(
        finals
            .iter()
            .all(|seg| seg.end_seconds - seg.start_seconds <= 16.04)
    );
    assert_eq!(run.duration, 35.0);
    assert!(run.detectors.endpoints.lengths().is_empty());
}

#[test]
fn test_rejected_pause_waits_once_then_silence_timeout() {
    let run = run(&pcm(&[(1.0, 0.1), (5.0, 0.0)]), &[0.1], 1600);
    let finals = finals(&run.events);
    assert_eq!(finals.len(), 1);
    assert_eq!(finals[0].boundary, "silence_timeout");
    assert_eq!(run.detectors.endpoints.lengths().len(), 1);
}

#[test]
fn test_silence_does_not_call_endpoint_or_recognizer() {
    let run = run(&vec![0.0; 160000], &[], 1600);
    assert!(run.events.is_empty());
    assert!(run.engine.calls.lock().unwrap().is_empty());
    assert!(run.detectors.endpoints.lengths().is_empty());
}

#[test]
fn test_voice_after_idle_vad_frame_overlap_keeps_full_preroll() {
    let run = run(&pcm(&[(0.3, 0.0), (1.0, 0.1)]), &[], 17);
    let final_ = finals(&run.events)[0];
    assert!(final_.start_seconds < 0.1);
    assert_eq!(final_.end_seconds, 1.3);
}

#[test]
fn test_stop_keeps_exact_tail_without_endpoint_call_and_is_idempotent() {
    let run = run(&[0.1; 33011], &[], 1600);
    assert!((finals(&run.events)[0].end_seconds - 33011.0 / 16000.0).abs() <= 0.0001);
    assert!(run.detectors.endpoints.lengths().is_empty());
    let calls = run.engine.calls.lock().unwrap();
    assert_eq!(calls.last().unwrap().audio.len(), 33011);
}

#[test]
fn test_cancel_releases_model_buffers_without_new_inference() {
    let detectors = Detectors::new(128000, &[]);
    let engine = Arc::new(Engine::default());
    let api = recognizer(engine.clone());
    let mut stream = api
        .create_stream(None, "", None, detectors.segmenter(), None)
        .unwrap();
    stream.feed(&[0.1; 32000], true).unwrap();
    let before = engine.calls.lock().unwrap().len();
    stream.cancel().unwrap();
    assert!(stream.closed());
    assert_eq!(stream.buffered_seconds(), 0.0);
    assert_eq!(detectors.segmenter.lock().unwrap().buffered_seconds(), 0.0);
    assert_eq!(engine.calls.lock().unwrap().len(), before);
    assert!(detectors.endpoints.lengths().is_empty());
    assert_eq!(detectors.resets.load(Ordering::Relaxed), 1);
}

#[test]
fn test_failed_endpoint_releases_stream_and_recurrent_state() {
    let detectors = Detectors::new(128000, &[f64::NAN]);
    let api = recognizer(Arc::new(Engine::default()));
    let mut stream = api
        .create_stream(None, "", None, detectors.segmenter(), None)
        .unwrap();
    let error = stream
        .feed(&pcm(&[(1.0, 0.1), (0.8, 0.0)]), true)
        .unwrap_err();
    assert_eq!(error.code, "invalid_model_output");
    assert!(error.message.contains("概率"));
    assert!(stream.closed());
    assert_eq!(stream.buffered_seconds(), 0.0);
    let segmenter = detectors.segmenter.lock().unwrap();
    assert_eq!(segmenter.buffered_seconds(), 0.0);
    assert_eq!(segmenter.endpoint_calls(), 0);
    assert_eq!(segmenter.last_endpoint_probability(), None);
    assert_eq!(detectors.resets.load(Ordering::Relaxed), 1);
}

#[test]
fn test_invalid_policy_rejected() {
    let base = EndpointOptions::default();
    for options in [
        EndpointOptions {
            max_wait_seconds: 0.3,
            ..base
        },
        EndpointOptions {
            endpoint_threshold: 1.1,
            ..base
        },
        EndpointOptions {
            max_segment_seconds: 0.01,
            ..base
        },
        EndpointOptions {
            speech_threshold: f64::NAN,
            ..base
        },
        EndpointOptions {
            post_roll_seconds: 0.7,
            ..base
        },
        EndpointOptions {
            pre_roll_seconds: 0.0,
            ..base
        },
    ] {
        assert_eq!(options.validate().unwrap_err().code, "invalid_options");
    }
}

#[test]
fn test_endpoint_controls_context_budget_not_policy() {
    let detectors = Detectors::new(32000, &[0.9]);
    let api = recognizer(Arc::new(Engine::default()));
    let mut stream = api
        .create_stream(None, "", None, detectors.segmenter(), None)
        .unwrap();
    stream.feed(&pcm(&[(4.0, 0.1), (0.8, 0.0)]), true).unwrap();
    {
        let segmenter = detectors.segmenter.lock().unwrap();
        assert_eq!(segmenter.context_samples(), 32000);
        assert!(segmenter.buffered_seconds() <= 2.04);
        assert_eq!(detectors.endpoints.lengths(), [32000]);
    }
    stream.cancel().unwrap();
}

#[test]
fn test_preroll_is_validated_against_injected_model_context() {
    let error = ModelSegmenter::new(
        Box::new(Speech(Arc::default())),
        Arc::new(Endpoints::new(1600, &[])),
        EndpointOptions::default(),
    )
    .err()
    .unwrap();
    assert_eq!(error.message, "前置音频不能超过端点模型上下文。");
}

#[test]
fn test_completed_endpoint_flushes_sentence_even_without_punctuation() {
    let detectors = Detectors::new(128000, &[0.9]);
    let api = recognizer(Arc::new(Engine {
        text: "finished",
        ..Engine::default()
    }));
    let mut stream = api
        .create_stream(None, "", None, detectors.segmenter(), None)
        .unwrap();
    let events = stream.feed(&pcm(&[(1.0, 0.1), (0.8, 0.0)]), true).unwrap();
    let sentence = events
        .iter()
        .find_map(|event| event.sentence.as_ref())
        .unwrap();
    assert_eq!(sentence.text, "finished");
    assert_eq!(sentence.boundary, "semantic_endpoint");
    stream.cancel().unwrap();
}
