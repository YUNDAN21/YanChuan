#[path = "../../lc-ort/tests/oracle/mod.rs"]
mod oracle;

use lc_asr_core::SpeechDetector;
use lc_ort::suppress_error_dialogs;
use lc_vad_silero::SileroVADModel;
use oracle::{Oracle, index};

#[test]
#[ignore = "requires LC_REAL_MODELS=1, LC_ORT_DLL, LC_MODELS and LC_ORACLE_DIR"]
fn real_silero_matches_cpu_c1_to_c4_by_bits() {
    suppress_error_dialogs();
    let oracle = Oracle::from_env();
    let model = SileroVADModel::from_path_with_threads(
        oracle.models.join("silero_vad.onnx"),
        &oracle.dll,
        4,
    )
    .unwrap();
    model.prepare().unwrap();
    let mut frame_count = 0;
    let mut different = 0;
    let mut first = None;
    let mut maximum = 0.0_f64;

    for run in oracle.runs() {
        let mut detector = model.create_detector();
        let frames = run.pcm.chunks_exact(detector.frame_samples());
        let expected = run.records("vad").collect::<Vec<_>>();
        assert_eq!(frames.len(), expected.len(), "{}", run.name);
        assert!(!expected.is_empty(), "{}", run.name);
        for (frame, (pcm, row)) in frames.zip(expected).enumerate() {
            assert_eq!(index(row, "frame"), frame);
            let expected = row["p"].as_f64().unwrap();
            let actual = detector.probability(pcm).unwrap();
            assert!(actual.is_finite() && expected.is_finite());
            let delta = (actual - expected).abs();
            maximum = maximum.max(delta);
            if actual.to_bits() != expected.to_bits() {
                different += 1;
                first.get_or_insert_with(|| {
                    format!(
                        "{} frame {frame}: Python {expected:?} ({:#018x}), Rust {actual:?} ({:#018x}), abs={delta:e}",
                        run.name,
                        expected.to_bits(),
                        actual.to_bits(),
                    )
                });
            }
            frame_count += 1;
        }
    }
    println!(
        "Silero: frames={frame_count}, different={different}, max_abs={maximum:.16e}, first={first:?}"
    );
    assert_eq!(different, 0, "first difference: {first:?}");
}
