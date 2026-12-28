use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use lc_asr_core::{AsrError, EndpointDetector, Result};
use lc_endpoint_smart_turn::SmartTurnEndpoint;
use lc_ort::{CPU_PROVIDER, InferenceSession, Tensor};
use lc_whisper_features::WhisperEndpointFeatures;

#[derive(Default)]
struct Session {
    inputs: Mutex<Vec<Vec<f32>>>,
}

impl InferenceSession for Session {
    fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>> {
        let [
            (
                "input_features",
                Tensor::F32 {
                    shape: [1, 80, 800],
                    data,
                },
            ),
        ] = inputs
        else {
            panic!("unexpected Smart Turn inputs");
        };
        self.inputs.lock().unwrap().push(data.to_vec());
        Ok(vec![vec![0.7, 0.2], vec![0.1]])
    }

    fn providers(&self) -> &[&str] {
        &[CPU_PROVIDER]
    }
}

#[test]
fn test_smart_turn_features_match_official_whisper_pipeline() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/fixtures/smart_turn");
    let session = Arc::new(Session::default());
    let endpoint = SmartTurnEndpoint::new(session.clone());
    let features = WhisperEndpointFeatures::new(128_000);
    for length in [5000, 128_000, 160_000] {
        let read = |name: &str| -> Vec<f32> {
            let bytes = fs::read(root.join(format!("{length}.{name}.f32"))).unwrap();
            let (words, remainder) = bytes.as_chunks::<4>();
            assert!(remainder.is_empty());
            words.iter().copied().map(f32::from_le_bytes).collect()
        };
        let input = read("input");
        assert_eq!(input.len(), length);
        let expected = read("official");
        let actual = features.extract(&input).unwrap();
        assert_eq!(actual.len(), 80 * 800);
        assert_eq!(actual.len(), expected.len());
        for (&actual, expected) in actual.iter().zip(expected) {
            assert!((actual - expected).abs() <= 1e-5 + 1e-5 * expected.abs());
        }
        assert_eq!(endpoint.probability(&input).unwrap(), f64::from(0.7_f32));
        let inputs = session.inputs.lock().unwrap();
        assert!(
            inputs
                .last()
                .unwrap()
                .iter()
                .zip(actual)
                .all(|(sent, actual)| { sent.to_bits() == actual.to_bits() })
        );
    }
}

#[test]
fn test_detection_components_run_with_other_functions_blocked() {
    let session = Arc::new(Session::default());
    let endpoint: Box<dyn EndpointDetector> = {
        let endpoint = SmartTurnEndpoint::new(session.clone());
        assert_eq!(endpoint.providers(), &[CPU_PROVIDER]);
        endpoint.prepare().unwrap();
        Box::new(endpoint)
    };
    assert_eq!(endpoint.context_samples(), 128_000);
    assert!(endpoint.probability(&[1.0; 16_000]).unwrap() > 0.5);
    assert_eq!(
        endpoint.probability(&[]).unwrap_err(),
        AsrError::new("invalid_audio", "输入必须是有效的 16 kHz 单声道浮点 PCM。")
    );
    let inputs = session.inputs.lock().unwrap();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0], vec![-1.5; 80 * 800]);
}

#[test]
fn invalid_endpoint_outputs_fail_warmup_and_inference() {
    struct Broken(f32);
    impl InferenceSession for Broken {
        fn providers(&self) -> &[&str] { &[CPU_PROVIDER] }
        fn run(&self, _: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>> {
            Ok(vec![vec![self.0]])
        }
    }
    for p in [f32::NAN, -0.1, 1.1] {
        let model = SmartTurnEndpoint::new(Arc::new(Broken(p)));
        assert_eq!(model.prepare().unwrap_err().code, "inference_failed");
        assert_eq!(model.probability(&[0.2; 512]).unwrap_err().code, "inference_failed");
    }
}
