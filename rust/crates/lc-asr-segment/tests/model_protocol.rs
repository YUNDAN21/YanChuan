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
fn long_final_frame_uses_real_end_without_endpoint() {
    for p in [0., 1.] {
        let speech = make_speech(16000, p);
        let calls = speech.calls.clone();
        let mut s = ModelSegmenter::new(
            Box::new(speech),
            Arc::new(Endpoint(3200)),
            EndpointOptions::default(),
        )
        .unwrap();
        assert!(s.feed(&vec![0.1; 12800], 0.).unwrap().is_empty());
        assert_eq!(
            s.try_flush(0.8).unwrap().map(|w| w.end),
            (p == 1.).then_some(0.8)
        );
        assert!(s.flush(0.8).is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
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

    // A short utterance cannot trigger the long-turn gap rule. In speaker
    // mode the pause timeout already decides this boundary without inference.
    let mut segmenter =
        ModelSegmenter::new(Box::new(Voice), Arc::new(Endpoint(16000)), options).unwrap();
    segmenter.prefer_pauses();
    assert!(segmenter.feed(&[0.1; 4096], 0.).unwrap().is_empty());
    let windows = segmenter.feed(&[0.; 9600], 0.256).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].boundary, "silence_timeout");
    assert_eq!(segmenter.endpoint_calls(), 0);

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

#[test]
fn clean_turn_gaps_are_opt_in_and_do_not_change_normal_vad() {
    for (enabled, pause, expected) in [(true, 0., 1), (false, 0., 0), (true, 0.01, 0)] {
        let mut segmenter = ModelSegmenter::new(
            Box::new(make_speech(512, 1.)),
            Arc::new(Endpoint(8000)),
            EndpointOptions::default(),
        )
        .unwrap();
        if enabled {
            segmenter.prefer_pauses();
        }
        let mut data = vec![0.2; 512 * 30];
        data.extend(vec![pause; 512 * 5]);
        data.extend([0.13; 512 * 23]);
        let actual = segmenter.feed(&data, 0.).unwrap();
        assert_eq!(actual.len(), expected);
        let tail = segmenter.flush(data.len() as f64 / 16000.).unwrap();
        assert_eq!(tail.segment_id, expected as u64);
        if enabled && expected == 1 {
            assert_eq!(actual[0].boundary, "speaker_pause");
            assert!(actual[0].end <= tail.start && tail.start < 1.12);
        }
    }
}

#[test]
fn rapid_turns_in_stationary_noise_tolerate_unaligned_pcm_packets() {
    let mut seed = 987u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed as f32 / u32::MAX as f32 * 2. - 1.) * 0.009
    };
    let data: Vec<_> = (0..42000)
        .map(|i| {
            if (4000..20000).contains(&i) || i >= 23200 {
                (i as f32 * 0.11).sin() * 0.12 + noise()
            } else {
                noise()
            }
        })
        .collect();
    for block in [131, 512, 2048, 42000] {
        let mut segmenter = ModelSegmenter::new(
            Box::new(make_speech(512, 1.)),
            Arc::new(Endpoint(8000)),
            EndpointOptions::default(),
        )
        .unwrap();
        segmenter.prefer_pauses();
        let mut finals = vec![];
        for (i, part) in data.chunks(block).enumerate() {
            finals.extend(segmenter.feed(part, (i * block) as f64 / 16000.).unwrap());
        }
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].boundary, "speaker_pause");
        assert!((1.25..1.45).contains(&finals[0].end));
        let tail = segmenter.flush(data.len() as f64 / 16000.).unwrap();
        assert_eq!(tail.segment_id, 1);
        assert!(tail.start >= finals[0].end);
    }
}
