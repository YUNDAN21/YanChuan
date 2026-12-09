mod support;

use std::fs;
use std::path::Path;

use lc_meetings::ApiProfile;
use lc_service::{
    AppearanceSettings, CaptionSettings, ConfigureChat, MeetingSettings, ModelSettings,
};
use serde_json::{Map, Value, json};
use support::Scratch;

#[test]
fn python_settings_files_round_trip_through_disk() {
    let scratch = Scratch::new();
    let fixtures: Map<String, Value> =
        serde_json::from_str(include_str!("fixtures/d2_settings_bytes.json")).unwrap();
    for (filename, expected) in fixtures {
        let mut expected = expected.as_str().unwrap().to_owned();
        if !cfg!(windows) {
            expected = expected.replace("\r\n", "\n");
            if filename == "model-settings.json" {
                // The production Windows fixture carries a drive-letter path.
                expected = expected
                    .replace("X:\\\\示例 模型目录", "/示例 模型目录")
                    .replace("目录\\\\示例.gguf", "目录/示例.gguf");
            }
        }
        let source = scratch.path().join(&filename);
        let copy = scratch.path().join("copy").join(&filename);
        fs::write(&source, expected.as_bytes()).unwrap();

        match filename.as_str() {
            "meeting-settings.json" => MeetingSettings::load(&source).unwrap().save(&copy).unwrap(),
            "meeting-appearance.json" => AppearanceSettings::load(&source)
                .unwrap()
                .save(&copy)
                .unwrap(),
            "caption-settings.json" => CaptionSettings::load(&source).unwrap().save(&copy).unwrap(),
            "model-settings.json" => ModelSettings::load(&source).unwrap().save(&copy).unwrap(),
            _ => panic!("unexpected Python fixture"),
        }
        assert!(
            fs::read(&copy).unwrap() == expected.as_bytes(),
            "{filename}"
        );
        assert!(!copy.with_extension("tmp").exists());
    }
}

#[test]
fn python_nullable_meeting_settings_round_trip_byte_for_byte() {
    let scratch = Scratch::new();
    let path = scratch.path().join("meeting-settings.json");
    let bytes = include_str!("fixtures/efix2_meeting_settings.json");
    let text = bytes.replace("\r\n", "\n");
    let expected = if cfg!(windows) {
        text.replace('\n', "\r\n")
    } else {
        text
    };
    fs::write(&path, expected.as_bytes()).unwrap();

    let settings = MeetingSettings::load(&path).unwrap();
    assert_eq!(settings.automatic_summary, None);
    assert_eq!(settings.base_url, None);
    assert_eq!(settings.api_key, None);
    assert_eq!(settings.protocol, None);
    assert_eq!(settings.model.as_deref(), Some(""));
    assert_eq!(settings.api_profiles[1].model, None);
    assert_eq!(settings.api_profiles[1].executable, None);
    assert_eq!(
        settings.api_profiles[1].protocol.as_deref(),
        Some("chat_completions")
    );
    settings.save(&path).unwrap();
    assert!(fs::read(&path).unwrap() == expected.as_bytes());
}

#[test]
fn nullable_legacy_values_are_projected_and_checked_when_saving() {
    let scratch = Scratch::new();
    let path = scratch.path().join("meeting-settings.json");
    for (field, message) in [
        (
            "interval_minutes",
            "'<=' not supported between instances of 'int' and 'NoneType'",
        ),
        (
            "chat_context_tokens",
            "聊天上下文容量须为至少 8192 的整数 token 数",
        ),
        ("chat_model", "问答模型名称无效"),
        ("chat_reasoning_effort", "不支持的思考强度"),
    ] {
        let mut input = Map::new();
        input.insert(field.to_owned(), Value::Null);
        let bytes = serde_json::to_vec(&input).unwrap();
        fs::write(&path, &bytes).unwrap();
        let settings = MeetingSettings::load(&path).unwrap();
        let configuration = settings.configuration(
            &AppearanceSettings::default(),
            &CaptionSettings::default(),
            scratch.path().join("meetings"),
        );
        assert_eq!(
            serde_json::to_value(configuration).unwrap().get(field),
            Some(&Value::Null)
        );
        assert_eq!(settings.save(&path).unwrap_err().message, message);
        assert!(fs::read(&path).unwrap() == bytes);
    }
}

#[test]
fn test_old_appearance_defaults_and_strict_validation() {
    let scratch = Scratch::new();
    let path = scratch.path().join("appearance.json");
    fs::write(&path, r#"{"mode":"dark","old_field":1}"#).unwrap();
    assert_eq!(
        AppearanceSettings::load(&path).unwrap(),
        AppearanceSettings {
            mode: "dark".into(),
            close_to_tray: false
        }
    );
    for literal in ["null", "1", "\"true\"", "[]"] {
        fs::write(
            &path,
            format!("{{\"mode\":\"dark\",\"close_to_tray\":{literal}}}"),
        )
        .unwrap();
        let error = AppearanceSettings::load(&path).unwrap_err();
        assert_eq!(error.message, "关闭后保留在托盘须为布尔值");
    }
}

#[test]
fn theme_and_tray_preference_are_saved_together() {
    let scratch = Scratch::new();
    let path = scratch.path().join("appearance.json");
    let settings = AppearanceSettings {
        mode: "dark".into(),
        ..AppearanceSettings::default()
    };
    settings.save(&path).unwrap();

    let mut settings = AppearanceSettings::load(&path).unwrap();
    settings.close_to_tray = true;
    settings.save(&path).unwrap();
    assert_eq!(AppearanceSettings::load(&path).unwrap(), settings);

    settings.mode = "light".into();
    settings.save(&path).unwrap();
    assert!(AppearanceSettings::load(&path).unwrap().close_to_tray);
}

#[test]
fn legacy_flat_meeting_settings_restore_selected_profile_and_custom_prompt() {
    let scratch = Scratch::new();
    let path = scratch.path().join("meeting-settings.json");
    fs::write(
        &path,
        r#"{
        "base_url":"http://127.0.0.1:1234/v1","model":"legacy",
        "summary_prompt":"自定义整理","prompt_templates":null,"api_profiles":null,
        "selected_prompt_template":"old-unused-value","unknown":true
    }"#,
    )
    .unwrap();
    let settings = MeetingSettings::load(&path).unwrap();
    assert_eq!(settings.api_profiles[0].model.as_deref(), Some("legacy"));
    assert_eq!(settings.summary_prompt, "自定义整理");
    assert_eq!(settings.prompt_templates.len(), 5);
    let custom = &settings.prompt_templates[4];
    assert_eq!(custom.name, "当前自定义");
    assert_eq!(custom.id, settings.selected_prompt_template);
    assert_eq!(custom.id.len(), 32);
    settings.save(&path).unwrap();
    assert!(MeetingSettings::load(&path).unwrap() == settings);
    assert!(!fs::read_to_string(path).unwrap().contains("\"unknown\""));
}

#[test]
fn old_profile_items_default_connection_and_selected_fields_drive_output() {
    let scratch = Scratch::new();
    let path = scratch.path().join("meeting-settings.json");
    fs::write(&path, r#"{
        "base_url":"outdated","model":"outdated",
        "prompt_templates":[{"id":"custom","name":"模板","prompt":"更新后的提示词"}],
        "selected_prompt_template":"custom",
        "api_profiles":[{"id":"old","name":"旧配置","base_url":"http://localhost:12","model":"selected"}],
        "selected_api_profile":"old"
    }"#).unwrap();
    let settings = MeetingSettings::load(&path).unwrap();
    assert_eq!(settings.api_profiles[0].connection, "http");
    assert_eq!(settings.api_profiles[0].executable.as_deref(), Some(""));
    assert_eq!(settings.base_url.as_deref(), Some("http://localhost:12"));
    assert_eq!(settings.model.as_deref(), Some("selected"));
    assert_eq!(settings.summary_prompt, "更新后的提示词");
    let configuration = settings.configuration(
        &AppearanceSettings::default(),
        &CaptionSettings::default(),
        Path::new("meetings").into(),
    );
    assert_eq!(configuration.recording_bytes_per_hour, 115_200_044);
    assert_eq!(configuration.model.as_deref(), Some("selected"));
}

#[test]
fn python_settings_can_reopen_unused_agent_and_caption_fields() {
    let scratch = Scratch::new();
    let settings_path = scratch.path().join("meeting-settings.json");
    fs::write(&settings_path, r#"{
        "base_url": null, "protocol": null, "selected_api_profile": "agent",
        "api_profiles": [{"id":"agent","name":"Agent","connection":"codex","base_url":null,"protocol":null}]
    }"#).unwrap();
    let settings = MeetingSettings::load(&settings_path).unwrap();
    assert_eq!(settings.selected_api_profile, "agent");
    assert_eq!(settings.api_profiles[0].connection, "codex");
    assert_eq!(settings.base_url, None);
    assert_eq!(settings.protocol, None);
    settings.save(&settings_path).unwrap();
    assert!(MeetingSettings::load(&settings_path).unwrap() == settings);

    let captions_path = scratch.path().join("caption-settings.json");
    for payload in [
        r#"{"enabled":false,"api_profile_id":{"unused":true}}"#,
        r#"{"display_mode":"original","api_profile_id":42}"#,
        r#"{"api_profile_id":[]}"#,
    ] {
        fs::write(&captions_path, payload).unwrap();
        assert_eq!(
            CaptionSettings::load(&captions_path)
                .unwrap()
                .api_profile_id,
            None
        );
    }
}

#[test]
fn caption_settings_bind_fields_in_python_order_and_validate_http_profile() {
    let input = |value: Value| CaptionSettings::from_fields(value.as_object().unwrap().clone());
    assert_eq!(
        input(json!({"enabled": 1, "display_mode": null, "watched": true}))
            .unwrap_err()
            .message,
        "CaptionSettings.__init__() got an unexpected keyword argument 'watched'"
    );
    assert_eq!(
        input(json!({"enabled": 1, "display_mode": []}))
            .unwrap_err()
            .message,
        "unhashable type: 'list'"
    );
    assert_eq!(
        input(json!({"enabled": 1, "target_language": null}))
            .unwrap_err()
            .message,
        "不支持的目标语言"
    );
    assert_eq!(
        input(json!({"enabled": 1})).unwrap_err().message,
        "自动翻译须为布尔值"
    );

    let mut settings = MeetingSettings::default();
    let mut captions = CaptionSettings {
        api_profile_id: Some("missing".into()),
        ..CaptionSettings::default()
    };
    assert_eq!(
        captions
            .validate_for_configuration(&settings)
            .unwrap_err()
            .message,
        "翻译 API 配置不存在"
    );
    captions.enabled = false;
    captions.validate_for_configuration(&settings).unwrap();
    captions.enabled = true;
    captions.api_profile_id = None;
    settings.api_profiles[0].connection = "codex".into();
    assert_eq!(
        captions
            .validate_for_configuration(&settings)
            .unwrap_err()
            .message,
        "请为字幕翻译选择 HTTP API 配置"
    );
    settings.api_profiles[0].connection = "http".into();
    assert_eq!(
        captions
            .validate_for_configuration(&settings)
            .unwrap_err()
            .message,
        "总结模型、密钥和超时时间需要有效配置"
    );
}

#[test]
fn chat_configuration_preserves_partial_fields_and_validates_in_order() {
    let mut settings = MeetingSettings::default();
    settings.api_profiles.push(ApiProfile {
        id: "second".into(),
        name: "第二个配置".into(),
        ..settings.api_profiles[0].clone()
    });
    let update =
        |id: Option<&str>, tokens, model: Option<&str>, effort: Option<&str>| ConfigureChat {
            api_profile_id: id.map(str::to_owned),
            context_tokens: tokens,
            model: model.map(str::to_owned),
            reasoning_effort: effort.map(str::to_owned),
        };

    let settings = settings
        .with_chat(update(None, Some(8192), Some(" model-a "), Some("high")))
        .ok()
        .unwrap();
    let same = settings
        .with_chat(update(Some(""), None, None, None))
        .ok()
        .unwrap();
    assert_eq!(same.chat_model.as_deref(), Some("model-a"));
    assert_eq!(same.chat_context_tokens, Some(8192));
    let switched = settings
        .with_chat(update(Some("second"), None, None, None))
        .ok()
        .unwrap();
    assert_eq!(switched.chat_model.as_deref(), Some(""));
    assert_eq!(switched.chat_reasoning_effort.as_deref(), Some("high"));

    let too_long = "字".repeat(1025);
    for (request, message) in [
        (
            update(Some("missing"), Some(1), Some(&too_long), Some("bad")),
            "请选择已有的聊天 API 配置",
        ),
        (
            update(None, Some(1), Some(&too_long), Some("bad")),
            "问答模型名称无效",
        ),
        (update(None, Some(1), None, Some("bad")), "不支持的思考强度"),
        (
            update(None, Some(1), None, None),
            "聊天上下文容量须为至少 8192 的整数 token 数",
        ),
    ] {
        assert_eq!(settings.with_chat(request).err().unwrap().message, message);
    }
}

#[test]
fn failed_settings_updates_do_not_replace_saved_file() {
    let scratch = Scratch::new();
    let path = scratch.path().join("meeting-settings.json");
    let mut settings = MeetingSettings::default();
    settings.save(&path).unwrap();
    let before = fs::read(&path).unwrap();
    settings.interval_minutes = Some(121);
    assert_eq!(
        settings.save(&path).unwrap_err().message,
        "自动总结间隔须为 1–120 分钟"
    );
    settings.interval_minutes = Some(120);
    settings.api_profiles.push(settings.api_profiles[0].clone());
    assert_eq!(
        settings.save(&path).unwrap_err().message,
        "API 配置 ID 不能重复"
    );
    assert!(fs::read(&path).unwrap() == before);
}
