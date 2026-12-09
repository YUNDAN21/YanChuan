use std::path::Path;

use lc_meetings::ApiProfile;
use lc_pycompat::JsonOptions;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{checked_choice, deserialize_settings, read_settings, write_settings};
use crate::{MeetingSettings, Result, ServiceError};

const DISPLAY_MODES: &[&str] = &["original", "bilingual", "translated"];
const LANGUAGES: &[&str] = &["zh", "ja", "en"];
const INVALID_MODE: &str = "不支持的字幕显示模式";
const INVALID_LANGUAGE: &str = "不支持的目标语言";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptionSettings {
    pub enabled: bool,
    pub display_mode: String,
    pub target_language: String,
    pub api_profile_id: Option<String>,
}

impl Default for CaptionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            display_mode: "bilingual".into(),
            target_language: "zh".into(),
            api_profile_id: None,
        }
    }
}

impl CaptionSettings {
    pub fn load(path: &Path) -> Result<Self> {
        read_settings(path)?.map_or_else(|| Ok(Self::default()), Self::from_fields)
    }

    pub fn from_fields(mut fields: Map<String, Value>) -> Result<Self> {
        for key in fields.keys() {
            if !matches!(
                key.as_str(),
                "enabled" | "display_mode" | "target_language" | "api_profile_id"
            ) {
                return Err(ServiceError::request_failed(format!(
                    "CaptionSettings.__init__() got an unexpected keyword argument '{key}'"
                )));
            }
        }
        if let Some(mode) = fields.get("display_mode") {
            checked_choice(mode, DISPLAY_MODES, INVALID_MODE)?;
        }
        if let Some(language) = fields.get("target_language") {
            checked_choice(language, LANGUAGES, INVALID_LANGUAGE)?;
        }
        if fields
            .get("enabled")
            .is_some_and(|enabled| !enabled.is_boolean())
        {
            return Err(ServiceError::request_failed("自动翻译须为布尔值"));
        }
        let uses_profile = fields.get("enabled") != Some(&Value::Bool(false))
            && fields.get("display_mode").and_then(Value::as_str) != Some("original");
        if let Some(value) = fields.get_mut("api_profile_id")
            && !value.is_string()
        {
            let supplied = match value {
                Value::Null => false,
                Value::Bool(value) => *value,
                Value::Number(value) => value.as_f64().is_none_or(|value| value != 0.0),
                Value::Array(value) => !value.is_empty(),
                Value::Object(value) => !value.is_empty(),
                Value::String(_) => unreachable!(),
            };
            if uses_profile && supplied {
                return Err(ServiceError::request_failed("翻译 API 配置不存在"));
            }
            *value = Value::Null;
        }
        deserialize_settings(Value::Object(fields))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        write_settings(
            path,
            self,
            JsonOptions {
                ensure_ascii: false,
                ..JsonOptions::default()
            },
        )
    }

    pub fn validate(&self) -> Result<()> {
        if !DISPLAY_MODES.contains(&self.display_mode.as_str()) {
            return Err(ServiceError::request_failed(INVALID_MODE));
        }
        if !LANGUAGES.contains(&self.target_language.as_str()) {
            return Err(ServiceError::request_failed(INVALID_LANGUAGE));
        }
        Ok(())
    }

    /// Validate a new caption preference before saving it or emitting configuration.
    pub fn validate_for_configuration(&self, settings: &MeetingSettings) -> Result<()> {
        self.validate()?;
        if !self.enabled || self.display_mode == "original" {
            return Ok(());
        }
        let profile = self
            .translation_profile(settings)
            .ok_or_else(|| ServiceError::request_failed("翻译 API 配置不存在"))?;
        if profile.connection != "http" {
            return Err(ServiceError::request_failed(
                "请为字幕翻译选择 HTTP API 配置",
            ));
        }
        Ok(profile.validate_for_inference("default")?)
    }

    pub(crate) fn translation_profile<'a>(
        &self,
        settings: &'a MeetingSettings,
    ) -> Option<&'a ApiProfile> {
        let id = self
            .api_profile_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(&settings.selected_api_profile);
        settings
            .api_profiles
            .iter()
            .find(|profile| profile.id == id)
    }
}
