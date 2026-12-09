use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lc_asr_core::{AsrError, EndpointDetector, Result, SpeechDetector, WindowSegmenter};
use lc_asr_segment::{EndpointOptions, ModelSegmenter};

struct Speech {
    frame: usize,
    probability: f64,
    calls: Arc<AtomicUsize>,
    resets: Arc<AtomicUsize>,
}

impl SpeechDetector for Speech {
    fn frame_samples(&self) -> usize {
        self.frame
    }
    fn probability(&mut self, pcm: &[f32]) -> Result<f64> {
        assert_eq!(pcm.len(), self.frame);
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.probability)
    }
    fn reset(&mut self) {
        self.resets.fetch_add(1, Ordering::Relaxed);
    }
}

struct Endpoint(usize);

impl EndpointDetector for Endpoint {
    fn context_samples(&self) -> usize {
        self.0
    }
    fn probability(&self, _: &[f32]) -> Result<f64> {
        panic!("unexpected endpoint call")
    }
}

fn make_speech(frame: usize, probability: f64) -> Speech {
    Speech {
        frame,
        probability,
        calls: Arc::default(),
        resets: Arc::default(),
    }
}

#[test]
fn offset_tolerance_and_underfilled_tail_match_python() {
    let speech = make_speech(512, 1.0);
    let calls = speech.calls.clone();
    let resets = speech.resets.clone();
    let mut segmenter = ModelSegmenter::new(
        Box::new(speech),
        Arc::new(Endpoint(3200)),
        EndpointOptions::default(),
    )
    .unwrap();
    assert_eq!(segmenter.lookback_seconds(), 0.2 + 512.0 / 16000.0);
    assert!(
        segmenter
            .feed(&[0.1; 511], -0.5 / 16000.0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(segmenter.buffered_seconds(), 511.0 / 16000.0);
    for offset in [511.501 / 16000.0, f64::NAN, f64::INFINITY] {
        assert_eq!(
            segmenter.feed(&[0.1], offset).unwrap_err().code,
            "invalid_audio_window"
        );
    }
    assert_eq!(
        segmenter
            .feed(&[f32::NAN], 511.0 / 16000.0)
            .unwrap_err()
            .code,
        "invalid_audio"
    );
    assert!(
        segmenter
            .feed(&[0.1; 2], 511.5 / 16000.0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(segmenter.buffered_seconds(), 513.0 / 16000.0);
    let final_ = segmenter.flush(513.0 / 16000.0).unwrap();
    assert_eq!(final_.boundary, "end");
    assert_eq!(final_.end.to_bits(), (513.0_f64 / 16000.0).to_bits());
    assert_eq!(segmenter.buffered_seconds(), 0.0);
    assert!(segmenter.flush(1.0).is_none());
    segmenter.close().unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        segmenter.feed(&[], 513.0 / 16000.0).unwrap_err(),
        AsrError::new("stream_closed", "分段器已经结束。")
    );
    drop(segmenter);
    assert_eq!(resets.load(Ordering::Relaxed), 1);
}

#[test]
fn validates_detector_frame_context_and_vad_output() {
    for frame in [0, 16001] {
        let error = ModelSegmenter::new(
            Box::new(make_speech(frame, 0.0)),
            Arc::new(Endpoint(3200)),
            EndpointOptions::default(),
        )
        .err()
        .unwrap();
        assert_eq!(error.message, "人声检测帧长必须在 1–16000 样本之间。");
    }
    let error = ModelSegmenter::new(
        Box::new(make_speech(512, 0.0)),
        Arc::new(Endpoint(0)),
        EndpointOptions::default(),
    )
    .err()
    .unwrap();
    assert_eq!(
        error,
        AsrError::new("invalid_options", "端点上下文必须是正整数样本数。")
    );
    for probability in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
        let mut segmenter = ModelSegmenter::new(
            Box::new(make_speech(1, probability)),
            Arc::new(Endpoint(3200)),
            EndpointOptions::default(),
        )
        .unwrap();
        let error = segmenter.feed(&[0.1], 0.0).unwrap_err();
        assert_eq!(error.code, "invalid_model_output");
        assert_eq!(error.message, "检测模型必须返回 [0, 1] 内的概率。");
    }
}

#[test]
fn dropping_an_open_model_segmenter_resets_the_detector_once() {
    let speech = make_speech(512, 1.0);
    let resets = speech.resets.clone();
    {
        let mut segmenter = ModelSegmenter::new(
            Box::new(speech),
            Arc::new(Endpoint(3200)),
            EndpointOptions::default(),
        )
        .unwrap();
        segmenter.feed(&[0.1; 512], 0.0).unwrap();
        assert_eq!(resets.load(Ordering::Relaxed), 0);
    }
    assert_eq!(resets.load(Ordering::Relaxed), 1);
}

#[test]
fn model_policy_runs_independently_through_partial_and_all_final_boundaries() {
    struct Voice;
    impl SpeechDetector for Voice {
        fn frame_samples(&self) -> usize {
            512
        }
        fn probability(&mut self, pcm: &[f32]) -> Result<f64> {
            assert_eq!(pcm.len(), 512);
            Ok(if pcm.iter().any(|sample| sample.abs() > 0.01) {
                1.0
            } else {
                0.0
            })
        }
        fn reset(&mut self) {}
    }

    struct Pause(f64);
    impl EndpointDetector for Pause {
        fn context_samples(&self) -> usize {
            16000
        }
        fn probability(&self, pcm: &[f32]) -> Result<f64> {
            assert!(pcm.len() <= self.context_samples());
            Ok(self.0)
        }
    }

    let options = EndpointOptions::default();
    let mut segmenter =
        ModelSegmenter::new(Box::new(Voice), Arc::new(Pause(0.9)), options).unwrap();
    assert_eq!(segmenter.options(), &options);
    assert!(segmenter.feed(&[0.1; 16000], 0.0).unwrap().is_empty());
    let partial = segmenter.partial(1.0).unwrap();
    assert_eq!(
        (partial.start, partial.end, partial.final_),
        (0.0, 1.0, false)
    );
    let windows = segmenter.feed(&[0.0; 12800], 1.0).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].boundary, "semantic_endpoint");
    assert!(windows[0].final_);
    assert!(segmenter.flush(1.8).is_none());
    assert_eq!(segmenter.buffered_seconds(), 0.0);

    let mut segmenter =
        ModelSegmenter::new(Box::new(Voice), Arc::new(Pause(0.1)), options).unwrap();
    assert!(segmenter.feed(&[0.1; 16000], 0.0).unwrap().is_empty());
    let windows = segmenter.feed(&[0.0; 33000], 1.0).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].boundary, "silence_timeout");
    assert_eq!(segmenter.endpoint_calls(), 1);

    let options = EndpointOptions {
        max_segment_seconds: 1.0,
        ..options
    };
    let mut segmenter =
        ModelSegmenter::new(Box::new(Voice), Arc::new(Pause(0.1)), options).unwrap();
    let windows = segmenter.feed(&[0.1; 17000], 0.0).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].boundary, "max_duration");
    assert_eq!(segmenter.endpoint_calls(), 0);
    assert_eq!(segmenter.flush(17000.0 / 16000.0).unwrap().boundary, "end");
}
