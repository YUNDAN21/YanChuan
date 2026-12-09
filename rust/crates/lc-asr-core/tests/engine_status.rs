use lc_asr_core::{EngineState, EngineStatus, Serializable};

#[test]
fn engine_status_matches_python_dataclass_bytes() {
    let mut status = EngineStatus::new("Qwen");
    status.state = EngineState::Ready;
    status.load_count = 1;
    status.load_seconds = 0.25;
    let expected = include_bytes!("fixtures/engine_status.json");
    assert_eq!(&serde_json::to_vec(&status).unwrap(), expected);
    assert_eq!(
        serde_json::from_slice::<EngineStatus>(expected).unwrap(),
        status
    );
    assert_eq!(
        status.to_dict(),
        serde_json::from_slice::<serde_json::Value>(expected).unwrap()
    );
}
