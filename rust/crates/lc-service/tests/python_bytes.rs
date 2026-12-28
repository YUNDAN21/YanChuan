use lc_pycompat::{JsonOptions, json_dumps};
use lc_service::{
    AppearanceSettings, CaptionSettings, Configuration, DeviceDto, MeetingSettings, ModelDownload,
    ModelInventory, ModelSettings, Snapshot,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn assert_bytes<T: DeserializeOwned + Serialize>(
    fixtures: &Value,
    key: &str,
    indent: Option<i32>,
    ensure_ascii: bool,
) {
    let expected = fixtures[key].as_str().unwrap();
    let dto: T = serde_json::from_str(expected).unwrap();
    let actual = json_dumps(
        &serde_json::to_value(dto).unwrap(),
        JsonOptions {
            ensure_ascii,
            indent,
            ..JsonOptions::default()
        },
    )
    .unwrap();
    let actual = if indent.is_some() && expected.contains("\r\n") {
        actual.replace('\n', "\r\n")
    } else {
        actual
    };
    assert_eq!(actual.as_bytes(), expected.as_bytes(), "{key}");
}

#[test]
fn settings_and_service_dtos_match_python_bytes() {
    let fixtures = serde_json::from_str(include_str!("fixtures/python_bytes.json")).unwrap();
    assert_bytes::<MeetingSettings>(&fixtures, "meeting_settings", Some(2), false);
    let defaults =
        serde_json::from_str::<MeetingSettings>(fixtures["meeting_defaults"].as_str().unwrap())
            .unwrap();
    assert!(MeetingSettings::default() == defaults);
    assert_bytes::<AppearanceSettings>(&fixtures, "appearance", None, true);
    assert_bytes::<CaptionSettings>(&fixtures, "caption", None, false);
    assert_bytes::<ModelSettings>(&fixtures, "model", Some(2), false);
    assert_bytes::<Configuration>(&fixtures, "configuration", None, false);
    assert_bytes::<Snapshot>(&fixtures, "snapshot", None, false);
    assert_bytes::<Snapshot>(&fixtures, "meeting_snapshot", None, false);
    assert_bytes::<ModelInventory>(&fixtures, "inventory", None, false);
    assert_bytes::<ModelDownload>(&fixtures, "download_native_progress", None, false);
    assert_bytes::<ModelDownload>(&fixtures, "download_idle", None, false);
    assert_bytes::<ModelDownload>(&fixtures, "download_progress", None, false);
    assert_bytes::<DeviceDto>(&fixtures, "device", None, false);
}

#[test]
fn legacy_settings_default_missing_members_and_reject_unknown_model_or_caption_keys() {
    let model: ModelSettings = serde_json::from_str(r#"{"selected_model":"qwen-1.7b"}"#).unwrap();
    assert_eq!(model.device, "vulkan");
    assert_eq!(model.selected_model, "qwen-1.7b");
    assert!(serde_json::from_str::<ModelSettings>(r#"{"runtime":"internal"}"#).is_err());
    assert!(serde_json::from_str::<CaptionSettings>(r#"{"watched":true}"#).is_err());
    let appearance: AppearanceSettings = serde_json::from_str(r#"{"mode":"dark"}"#).unwrap();
    assert!(!appearance.close_to_tray);
}
