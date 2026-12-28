use std::sync::{Arc, Mutex};

use lc_asr_core::{AsrError, Result, SpeechDetector};
use lc_ort::{CPU_PROVIDER, InferenceSession, Tensor};
use lc_vad_silero::{SileroSpeechDetector, SileroVADModel};

struct Call {
    audio: Vec<f32>,
    state: Vec<f32>,
}

#[derive(Default)]
struct Session {
    calls: Mutex<Vec<Call>>,
}

impl InferenceSession for Session {
    fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>> {
        let [
            (
                "input",
                Tensor::F32 {
                    shape: [1, 576],
                    data: audio,
                },
            ),
            (
                "state",
                Tensor::F32 {
                    shape: [2, 1, 128],
                    data: state,
                },
            ),
            (
                "sr",
                Tensor::I64 {
                    shape: [],
                    data: [16_000],
                },
            ),
        ] = inputs
        else {
            panic!("unexpected Silero inputs");
        };
        self.calls.lock().unwrap().push(Call {
            audio: audio.to_vec(),
            state: state.to_vec(),
        });
        Ok(vec![
            vec![0.8, 0.1],
            state.iter().map(|x| x + 1.0).collect(),
        ])
    }

    fn providers(&self) -> &[&str] {
        &[CPU_PROVIDER]
    }
}

#[test]
fn test_shared_session_keeps_independent_vad_states() {
    let session = Arc::new(Session::default());
    let mut left = SileroSpeechDetector::new(session.clone());
    let mut right = SileroSpeechDetector::new(session.clone());
    assert_eq!(left.frame_samples(), 512);
    assert_eq!(left.probability(&[0.1; 512]).unwrap(), f64::from(0.8_f32));
    left.probability(&[0.2; 512]).unwrap();
    right.probability(&[0.3; 512]).unwrap();
    left.reset();
    left.probability(&[1.0; 512]).unwrap();

    let calls = session.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for (call, (state, context, frame)) in calls.iter().zip([
        (0.0, 0.0, 0.1),
        (1.0, 0.1, 0.2),
        (0.0, 0.0, 0.3),
        (0.0, 0.0, 1.0),
    ]) {
        assert_eq!(call.state, [state; 256]);
        assert_eq!(call.audio[..64], [context; 64]);
        assert_eq!(call.audio[64..], [frame; 512]);
    }
}

#[test]
fn test_vad_rejects_wrong_frame_length() {
    let session = Arc::new(Session::default());
    let mut vad = SileroSpeechDetector::new(session.clone());
    assert_eq!(
        vad.probability(&[1.0; 1600]).unwrap_err(),
        AsrError::new("invalid_audio", "Silero 接收每帧 512 个 16 kHz 样本。")
    );
    for pcm in [&[][..], &[f32::NAN; 512][..]] {
        assert_eq!(
            vad.probability(pcm).unwrap_err(),
            AsrError::new("invalid_audio", "输入必须是有效的 16 kHz 单声道浮点 PCM。")
        );
    }
    assert!(session.calls.lock().unwrap().is_empty());
}

#[test]
fn test_detection_components_run_with_other_functions_blocked() {
    let session = Arc::new(Session::default());
    let model = SileroVADModel::new(session.clone());
    model.prepare().unwrap();
    let mut left = model.create_detector();
    let mut right = model.create_detector();
    assert!(left.probability(&[1.0; 512]).unwrap() > 0.5);
    right.probability(&[0.5; 512]).unwrap();
    assert_eq!(model.providers(), &[CPU_PROVIDER]);
    let calls = session.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].audio, [0.0; 576]);
    for call in calls.iter() {
        assert_eq!(call.state, [0.0; 256]);
        assert_eq!(call.audio[..64], [0.0; 64]);
    }
}

#[test]
fn invalid_outputs_do_not_advance_state_or_context() {
    struct Broken(f32, f32);
    impl InferenceSession for Broken {
        fn providers(&self) -> &[&str] { &[CPU_PROVIDER] }
        fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>> {
            let Tensor::F32 { data: state, .. } = &inputs[1].1 else { panic!() };
            let Tensor::F32 { data: audio, .. } = &inputs[0].1 else { panic!() };
            assert_eq!(*state, [0.; 256]);
            assert_eq!(audio[..64], [0.; 64]);
            Ok(vec![vec![self.0], vec![self.1; 256]])
        }
    }
    for (p, state) in [(f32::NAN, 1.), (-0.1, 1.), (1.1, 1.), (0.5, f32::NAN)] {
        let model = SileroVADModel::new(Arc::new(Broken(p, state)));
        assert_eq!(model.prepare().unwrap_err().code, "inference_failed");
        let mut detector = model.create_detector();
        for _ in 0..2 {
            assert_eq!(detector.probability(&[0.5; 512]).unwrap_err().code, "inference_failed");
        }
    }
}
