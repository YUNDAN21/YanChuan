#![cfg(windows)]

use lc_service::{MeetingRecordingInfo, ModelAssetDto};

#[test]
fn path_dtos_project_python_strings_and_preserve_null() {
    let mut recording = MeetingRecordingInfo {
        meeting_id: "meeting".into(),
        recording_path: Some(r"\\?\D:\会议\recording.wav".into()),
    };
    let value = serde_json::to_value(&recording).unwrap();
    assert_eq!(value["recording_path"], r"D:\会议\recording.wav");
    assert_eq!(
        recording.recording_path.as_deref().unwrap().to_str(),
        Some(r"\\?\D:\会议\recording.wav")
    );
    recording.recording_path = None;
    let value = serde_json::to_value(&recording).unwrap();
    assert_eq!(value.get("recording_path"), Some(&serde_json::Value::Null));

    let mut model = ModelAssetDto {
        id: "silero".into(),
        name: "Silero".into(),
        kind: "segmentation".into(),
        ready: true,
        path: r"\\?\UNC\server\share\models\silero_vad.onnx".into(),
    };
    let value = serde_json::to_value(&model).unwrap();
    assert_eq!(value["path"], r"\\server\share\models\silero_vad.onnx");
    model.path.clear();
    assert_eq!(serde_json::to_value(&model).unwrap()["path"], "");
}
