#[path = "../../lc-ort/tests/oracle/mod.rs"]
mod oracle;

use std::fs;
use std::sync::{Arc, Mutex};

use lc_asr_core::{EndpointDetector, Result};
use lc_endpoint_smart_turn::SmartTurnEndpoint;
use lc_ort::{CpuSession, InferenceSession, Tensor, cpu_session, suppress_error_dialogs};
use oracle::{Oracle, index, read_f32};
use serde_json::{Value, json};

struct CapturedSession {
    cpu: CpuSession,
    features: Mutex<Vec<f32>>,
}

impl InferenceSession for CapturedSession {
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
        let mut features = self.features.lock().unwrap();
        features.clear();
        features.extend_from_slice(data);
        self.cpu.run(inputs)
    }

    fn providers(&self) -> &[&str] {
        self.cpu.providers()
    }
}

#[test]
#[ignore = "requires LC_REAL_MODELS=1, LC_ORT_DLL, LC_MODELS and LC_ORACLE_DIR"]
fn real_smart_turn_matches_cpu_c1_to_c4_probes() {
    suppress_error_dialogs();
    let oracle = Oracle::from_env();
    let session = Arc::new(CapturedSession {
        cpu: cpu_session(
            oracle.models.join("smart-turn-v3.2-cpu.onnx"),
            &oracle.dll,
            4,
        )
        .unwrap(),
        features: Mutex::new(Vec::new()),
    });
    let model = SmartTurnEndpoint::new(session.clone());
    model.prepare().unwrap();

    let features = oracle.root.join("runs/cpu/features");
    let mut probability_max = (0.0_f64, String::new(), 0);
    let mut feature_max = (0.0_f64, String::new(), 0);
    let mut probes = 0;
    let mut compared_features = 0;
    for run in oracle.runs() {
        let endpoints = run.records("endpoint").collect::<Vec<_>>();
        assert!(!endpoints.is_empty(), "{}", run.name);
        for (probe, row) in endpoints.into_iter().enumerate() {
            assert_eq!(index(row, "probe"), probe);
            let start = index(row, "context_start");
            let end = start + index(row, "context_samples");
            let actual = model.probability(&run.pcm[start..end]).unwrap();
            let expected = row["p"].as_f64().unwrap();
            assert!(actual.is_finite() && expected.is_finite());
            let delta = (actual - expected).abs();
            if probability_max.1.is_empty() || delta > probability_max.0 {
                probability_max = (delta, run.name.clone(), probe);
            }
            probes += 1;

            if probe < 3 {
                let stem = features.join(format!("{}__probe{probe}", run.name));
                let sidecar: Value =
                    serde_json::from_slice(&fs::read(stem.with_extension("json")).unwrap())
                        .unwrap();
                assert_eq!(sidecar, json!({"dtype": "f32", "shape": [1, 80, 800]}));
                let expected = read_f32(&stem.with_extension("f32"));
                let actual = session.features.lock().unwrap();
                assert_eq!(actual.len(), expected.len());
                for (&actual, expected) in actual.iter().zip(expected) {
                    assert!(actual.is_finite() && expected.is_finite());
                    let delta = (f64::from(actual) - f64::from(expected)).abs();
                    if feature_max.1.is_empty() || delta > feature_max.0 {
                        feature_max = (delta, run.name.clone(), probe);
                    }
                }
                compared_features += 1;
            }
        }
    }
    println!(
        "Smart Turn: probes={probes}, probability_max_abs={:.16e} at {} probe {}; feature_tensors={compared_features}, feature_max_abs={:.16e} at {} probe {}",
        probability_max.0,
        probability_max.1,
        probability_max.2,
        feature_max.0,
        feature_max.1,
        feature_max.2
    );
    assert!(probability_max.0 <= 1e-4, "{probability_max:?}");
    assert!(feature_max.0 <= 1e-5, "{feature_max:?}");
}
