use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use lc_meetings::profiles::ApiProfileLibrary;
use lc_meetings::recordings::validate_retention;
use lc_meetings::templates::PromptTemplateLibrary;
use lc_meetings::templates::{SUMMARY_SYSTEM_PROMPT, default_prompt_templates};
use lc_meetings::{ApiProfile, PromptTemplate};
use lc_pycompat::{JsonOptions, json_dumps, strip};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{AppearanceSettings, CaptionSettings, ConfigureChat, Result, ServiceError};

const INVALID_SETTINGS: &str = "设置文件格式无效";
pub const RECORDING_BYTES_PER_HOUR: u64 = 16_000 * 4 * 3600 + 44;

/// Zero keeps the original WAV. Other values are Opus targets per input track.
pub const fn supported_recording_kbps(kbps: u32) -> bool {
    matches!(kbps, 0 | 16 | 24 | 32 | 64)
}

pub(crate) fn read_settings(path: &Path) -> Result<Option<Map<String, Value>>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| ServiceError::request_failed(INVALID_SETTINGS)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ServiceError::request_failed(error.to_string())),
    }
}

pub(crate) fn deserialize_settings<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| ServiceError::request_failed(INVALID_SETTINGS))
}

pub(crate) fn write_settings(
    path: &Path,
    settings: &impl Serialize,
    options: JsonOptions<'_>,
) -> Result<()> {
    let value = serde_json::to_value(settings)
        .map_err(|_| ServiceError::request_failed(INVALID_SETTINGS))?;
    let text =
        json_dumps(&value, options).map_err(|_| ServiceError::request_failed(INVALID_SETTINGS))?;
    let text = windows_newlines(text);
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    (|| -> io::Result<()> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let _owner = lc_meetings::ownership::acquire(&path.with_extension("lc-settings.lock"))?;
        let mut file = fs::File::create_new(&temporary)?;
        let write = file.write_all(text.as_bytes());
        drop(file);
        let result = write.and_then(|()| fs::rename(&temporary, path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    })()
    .map_err(|error| ServiceError::request_failed(error.to_string()))
}

pub(crate) fn checked_choice<'a>(
    value: &'a Value,
    choices: &[&str],
    invalid: &str,
) -> Result<&'a str> {
    match value {
        Value::Array(_) => Err(ServiceError::request_failed("unhashable type: 'list'")),
        Value::Object(_) => Err(ServiceError::request_failed("unhashable type: 'dict'")),
        _ => value
            .as_str()
            .filter(|choice| choices.contains(choice))
            .ok_or_else(|| ServiceError::request_failed(invalid)),
    }
}

pub(crate) fn windows_newlines(text: String) -> String {
    if cfg!(windows) {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

/// Normalized meeting settings. Load legacy null or missing lists before constructing this DTO.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingSettings {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub interval_minutes: Option<i64>,
    pub automatic_summary: Option<bool>,
    pub summary_prompt: String,
    pub prompt_templates: Vec<PromptTemplate>,
    pub selected_prompt_template: String,
    pub protocol: Option<String>,
    pub api_profiles: Vec<ApiProfile>,
    pub selected_api_profile: String,
    pub chat_api_profile: Option<String>,
    pub chat_context_tokens: Option<i64>,
    pub chat_model: Option<String>,
    pub chat_reasoning_effort: Option<String>,
    pub recording_retention: String,
    pub recording_retention_count: i64,
    #[serde(default)]
    pub recording_kbps: u32,
}

impl Default for MeetingSettings {
    fn default() -> Self {
        let base_url = Some("http://127.0.0.1:1234/v1".to_owned());
        let protocol = Some("chat_completions".to_owned());
        Self {
            api_profiles: vec![ApiProfile {
                id: "default".into(),
                name: "默认 API".into(),
                base_url: base_url.clone(),
                model: Some(String::new()),
                api_key: Some(String::new()),
                protocol: protocol.clone(),
                connection: "http".into(),
                executable: Some(String::new()),
            }],
            base_url,
            model: Some(String::new()),
            api_key: Some(String::new()),
            interval_minutes: Some(5),
            automatic_summary: Some(true),
            summary_prompt: SUMMARY_SYSTEM_PROMPT.into(),
            prompt_templates: default_prompt_templates(),
            selected_prompt_template: "general".into(),
            protocol,
            selected_api_profile: "default".into(),
            chat_api_profile: None,
            chat_context_tokens: Some(272_000),
            chat_model: Some(String::new()),
            chat_reasoning_effort: Some("default".into()),
            recording_retention: "none".into(),
            recording_retention_count: 10,
            recording_kbps: 0,
        }
    }
}

impl MeetingSettings {
    pub fn load(path: &Path) -> Result<Self> {
        let Some(mut fields) = read_settings(path)? else {
            return Ok(Self::default());
        };
        let legacy_templates = fields.get("prompt_templates").is_none_or(Value::is_null);
        let legacy_profiles = fields.get("api_profiles").is_none_or(Value::is_null);
        if legacy_templates {
            fields.remove("prompt_templates");
            fields.insert("selected_prompt_template".into(), Value::from("general"));
            if fields.get("summary_prompt") == Some(&Value::Null) {
                return Err(ServiceError::request_failed(
                    "'NoneType' object has no attribute 'strip'",
                ));
            }
        } else {
            fields.swap_remove("summary_prompt");
        }
        if legacy_profiles {
            fields.remove("api_profiles");
        } else {
            // The selected profile supplies these fields when the library is present.
            for key in ["base_url", "model", "api_key", "protocol"] {
                fields.swap_remove(key);
            }
        }
        let Value::Object(mut defaults) = serde_json::to_value(Self::default())
            .expect("meeting settings defaults are serializable")
        else {
            unreachable!();
        };
        for (key, value) in &mut defaults {
            if let Some(stored) = fields.swap_remove(key) {
                *value = stored;
            }
        }
        let mut settings: Self = deserialize_settings(Value::Object(defaults))?;
        if !supported_recording_kbps(settings.recording_kbps) {
            settings.recording_kbps = 0;
        }
        validate_retention(
            &settings.recording_retention,
            settings.recording_retention_count,
        )?;
        if legacy_templates && settings.summary_prompt != SUMMARY_SYSTEM_PROMPT {
            let mut library = settings.template_library()?;
            let template = library.add("当前自定义", &settings.summary_prompt)?;
            settings.prompt_templates = library.templates().to_vec();
            settings.selected_prompt_template = template.id;
        }
        if legacy_profiles {
            let profile = &mut settings.api_profiles[0];
            profile.base_url.clone_from(&settings.base_url);
            profile.model.clone_from(&settings.model);
            profile.api_key.clone_from(&settings.api_key);
            profile.protocol.clone_from(&settings.protocol);
        }
        let templates = settings.template_library()?;
        let profiles = settings.profile_library()?;
        settings.sync_selected(&profiles, &templates);
        Ok(settings)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        validate_retention(&self.recording_retention, self.recording_retention_count)?;
        let profiles = self.profile_library()?;
        let templates = self.template_library()?;
        self.validate_chat_and_schedule()?;
        let mut settings = self.clone();
        settings.sync_selected(&profiles, &templates);
        write_settings(
            path,
            &settings,
            JsonOptions {
                ensure_ascii: false,
                indent: Some(2),
                ..JsonOptions::default()
            },
        )
    }

    pub fn validate(&self) -> Result<()> {
        validate_retention(&self.recording_retention, self.recording_retention_count)?;
        self.profile_library()?;
        self.template_library()?;
        self.validate_chat_and_schedule()
    }

    fn validate_chat_and_schedule(&self) -> Result<()> {
        if self
            .chat_model
            .as_ref()
            .is_none_or(|model| model.chars().count() > 1024)
        {
            return Err(ServiceError::request_failed("问答模型名称无效"));
        }
        if !matches!(
            self.chat_reasoning_effort.as_deref(),
            Some("default" | "none" | "low" | "medium" | "high" | "xhigh" | "max")
        ) {
            return Err(ServiceError::request_failed("不支持的思考强度"));
        }
        if self.chat_context_tokens.is_none_or(|tokens| tokens < 8192) {
            return Err(ServiceError::request_failed(
                "聊天上下文容量须为至少 8192 的整数 token 数",
            ));
        }
        let minutes = self.interval_minutes.ok_or_else(|| {
            ServiceError::request_failed(
                "'<=' not supported between instances of 'int' and 'NoneType'",
            )
        })?;
        if !(1..=120).contains(&minutes) {
            return Err(ServiceError::request_failed("自动总结间隔须为 1–120 分钟"));
        }
        Ok(())
    }

    pub fn profile_library(&self) -> Result<ApiProfileLibrary> {
        Ok(ApiProfileLibrary::new(
            self.api_profiles.clone(),
            self.selected_api_profile.clone(),
        )?)
    }

    pub fn template_library(&self) -> Result<PromptTemplateLibrary> {
        Ok(PromptTemplateLibrary::new(
            self.prompt_templates.clone(),
            self.selected_prompt_template.clone(),
        )?)
    }

    fn sync_selected(&mut self, profiles: &ApiProfileLibrary, templates: &PromptTemplateLibrary) {
        self.summary_prompt.clone_from(&templates.selected().prompt);
        let selected = profiles.selected();
        self.base_url.clone_from(&selected.base_url);
        self.model.clone_from(&selected.model);
        self.api_key.clone_from(&selected.api_key);
        self.protocol.clone_from(&selected.protocol);
    }

    pub fn with_profiles(&self, profiles: Vec<ApiProfile>, selected_id: &str) -> Result<Self> {
        let mut settings = self.clone();
        settings.api_profiles = profiles;
        settings.selected_api_profile = selected_id.into();
        let library = settings.profile_library()?;
        library.selected().validate_for_inference("default")?;
        settings.sync_selected(&library, &settings.template_library()?);
        Ok(settings)
    }

    pub fn with_templates(
        &self,
        templates: Vec<PromptTemplate>,
        selected_id: &str,
    ) -> Result<Self> {
        let mut settings = self.clone();
        settings.prompt_templates = templates;
        settings.selected_prompt_template = selected_id.into();
        let templates = settings.template_library()?;
        settings.sync_selected(&settings.profile_library()?, &templates);
        Ok(settings)
    }

    pub fn with_schedule(&self, minutes: i64, automatic: bool) -> Result<Self> {
        let mut settings = self.clone();
        settings.interval_minutes = Some(minutes);
        settings.automatic_summary = Some(automatic);
        settings.validate()?;
        Ok(settings)
    }

    pub fn with_chat(&self, request: ConfigureChat) -> Result<Self> {
        let current = self
            .chat_api_profile
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(&self.selected_api_profile);
        let selected = request
            .api_profile_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(current);
        if !self
            .api_profiles
            .iter()
            .any(|profile| profile.id == selected)
        {
            return Err(ServiceError::request_failed("请选择已有的聊天 API 配置"));
        }
        let mut settings = self.clone();
        settings.chat_api_profile = Some(selected.into());
        if let Some(tokens) = request.context_tokens {
            settings.chat_context_tokens = Some(tokens);
        }
        if let Some(model) = request.model {
            settings.chat_model = Some(strip(&model).into());
        } else if selected != current {
            settings.chat_model = Some(String::new());
        }
        if let Some(effort) = request.reasoning_effort {
            settings.chat_reasoning_effort = Some(effort);
        }
        settings.validate()?;
        Ok(settings)
    }

    pub fn configuration(
        &self,
        appearance: &AppearanceSettings,
        captions: &CaptionSettings,
        recording_directory: PathBuf,
    ) -> Configuration {
        Configuration {
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            api_key: self.api_key.clone(),
            interval_minutes: self.interval_minutes,
            automatic_summary: self.automatic_summary,
            summary_prompt: self.summary_prompt.clone(),
            prompt_templates: self.prompt_templates.clone(),
            selected_prompt_template: self.selected_prompt_template.clone(),
            protocol: self.protocol.clone(),
            api_profiles: self.api_profiles.clone(),
            selected_api_profile: self.selected_api_profile.clone(),
            chat_api_profile: self.chat_api_profile.clone(),
            chat_context_tokens: self.chat_context_tokens,
            chat_model: self.chat_model.clone(),
            chat_reasoning_effort: self.chat_reasoning_effort.clone(),
            recording_retention: self.recording_retention.clone(),
            recording_retention_count: self.recording_retention_count,
            recording_kbps: self.recording_kbps,
            appearance: appearance.mode.clone(),
            close_to_tray: appearance.close_to_tray,
            captions: captions.clone(),
            recording_directory,
            recording_bytes_per_hour: if self.recording_kbps == 0 {
                RECORDING_BYTES_PER_HOUR
            } else {
                u64::from(self.recording_kbps) * 900_000
            },
        }
    }
}

/// Configuration includes credentials and is sent only over the trusted local pipe.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Configuration {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub interval_minutes: Option<i64>,
    pub automatic_summary: Option<bool>,
    pub summary_prompt: String,
    pub prompt_templates: Vec<PromptTemplate>,
    pub selected_prompt_template: String,
    pub protocol: Option<String>,
    pub api_profiles: Vec<ApiProfile>,
    pub selected_api_profile: String,
    pub chat_api_profile: Option<String>,
    pub chat_context_tokens: Option<i64>,
    pub chat_model: Option<String>,
    pub chat_reasoning_effort: Option<String>,
    pub recording_retention: String,
    pub recording_retention_count: i64,
    #[serde(default)]
    pub recording_kbps: u32,
    pub appearance: String,
    pub close_to_tray: bool,
    pub captions: CaptionSettings,
    #[serde(serialize_with = "lc_meetings::path::serialize")]
    pub recording_directory: PathBuf,
    pub recording_bytes_per_hour: u64,
}
