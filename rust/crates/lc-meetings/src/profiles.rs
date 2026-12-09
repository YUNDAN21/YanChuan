use std::collections::BTreeSet;

use lc_pycompat::strip;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocols::{validate_api_url, validate_protocol};
use crate::{MeetingError, Result};

const MISSING: &str = "API 配置不存在";
const REQUIRED: &str = "至少保留一个 API 配置";

fn empty_text() -> Option<String> {
    Some(String::new())
}
fn chat_completions() -> Option<String> {
    Some("chat_completions".into())
}
fn http() -> String {
    "http".into()
}

fn require_text(value: Option<&str>) -> Result<&str> {
    value.ok_or_else(|| MeetingError::request_failed("'NoneType' object has no attribute 'strip'"))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiProfile {
    pub id: String,
    pub name: String,
    #[serde(default = "empty_text")]
    pub base_url: Option<String>,
    #[serde(default = "empty_text")]
    pub model: Option<String>,
    #[serde(default = "empty_text")]
    pub api_key: Option<String>,
    #[serde(default = "chat_completions")]
    pub protocol: Option<String>,
    #[serde(default = "http")]
    pub connection: String,
    #[serde(default = "empty_text")]
    pub executable: Option<String>,
}

impl ApiProfile {
    pub fn validate(&self) -> Result<()> {
        if strip(&self.id).is_empty() || strip(&self.name).is_empty() {
            return Err(MeetingError::request_failed("API 配置名称不能为空"));
        }
        match self.connection.as_str() {
            "http" => {
                validate_api_url(require_text(self.base_url.as_deref())?)?;
                validate_protocol(self.protocol.as_deref().unwrap_or_default())
            }
            "codex" | "agy" => Ok(()),
            _ => Err(MeetingError::request_failed("不支持的 AI 连接方式")),
        }
    }

    /// Validate the selected profile for inference without contacting its provider.
    pub fn validate_for_inference(&self, reasoning_effort: &str) -> Result<()> {
        let valid_effort = matches!(
            reasoning_effort,
            "default" | "none" | "low" | "medium" | "high" | "xhigh" | "max"
        );
        match self.connection.as_str() {
            "http" => {
                validate_api_url(require_text(self.base_url.as_deref())?)?;
                validate_protocol(self.protocol.as_deref().unwrap_or_default())?;
                if strip(require_text(self.model.as_deref())?).is_empty()
                    || strip(require_text(self.api_key.as_deref())?).is_empty()
                {
                    return Err(MeetingError::request_failed(
                        "总结模型、密钥和超时时间需要有效配置",
                    ));
                }
                if !valid_effort {
                    return Err(MeetingError::request_failed("不支持的思考强度"));
                }
            }
            agent @ ("codex" | "agy") => {
                let invalid = || MeetingError::request_failed("本地 Agent 路径或模型无效");
                let model = self.model.as_deref().ok_or_else(invalid)?;
                let executable = self.executable.as_deref().ok_or_else(invalid)?;
                if strip(model).starts_with('-')
                    || model.contains('\0')
                    || executable.contains('\0')
                {
                    return Err(invalid());
                }
                if !valid_effort || (agent == "agy" && reasoning_effort == "none") {
                    let label = if agent == "agy" {
                        "Antigravity (agy)"
                    } else {
                        "Codex"
                    };
                    return Err(MeetingError::request_failed(format!(
                        "{label} 不支持所选思考强度"
                    )));
                }
            }
            _ => return Err(MeetingError::request_failed("不支持的本地 Agent")),
        }
        Ok(())
    }
}

pub struct ApiProfileLibrary {
    profiles: Vec<ApiProfile>,
    selected_id: String,
}

impl ApiProfileLibrary {
    pub fn new(profiles: Vec<ApiProfile>, selected_id: String) -> Result<Self> {
        if profiles.is_empty() {
            return Err(MeetingError::request_failed(REQUIRED));
        }
        let mut ids = BTreeSet::new();
        for profile in &profiles {
            profile.validate()?;
            if !ids.insert(&profile.id) {
                return Err(MeetingError::request_failed("API 配置 ID 不能重复"));
            }
        }
        if !ids.contains(&selected_id) {
            return Err(MeetingError::request_failed(MISSING));
        }
        Ok(Self {
            profiles,
            selected_id,
        })
    }

    pub fn profiles(&self) -> &[ApiProfile] {
        &self.profiles
    }

    pub fn selected_id(&self) -> &str {
        &self.selected_id
    }

    pub fn selected(&self) -> &ApiProfile {
        self.profiles
            .iter()
            .find(|item| item.id == self.selected_id)
            .expect("valid selected profile")
    }

    pub fn select(&mut self, id: &str) -> Result<()> {
        if !self.profiles.iter().any(|profile| profile.id == id) {
            return Err(MeetingError::request_failed(MISSING));
        }
        self.selected_id = id.into();
        Ok(())
    }

    pub fn add(&mut self, mut profile: ApiProfile) -> Result<ApiProfile> {
        profile.id = Uuid::new_v4().simple().to_string();
        profile.name = strip(&profile.name).into();
        for value in [
            &mut profile.base_url,
            &mut profile.model,
            &mut profile.api_key,
            &mut profile.executable,
        ] {
            *value = Some(strip(require_text(value.as_deref())?).into());
        }
        profile.validate()?;
        self.profiles.push(profile.clone());
        self.selected_id.clone_from(&profile.id);
        Ok(profile)
    }

    pub fn update(&mut self, id: &str, profile: ApiProfile) -> Result<()> {
        let current = self
            .profiles
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or_else(|| MeetingError::request_failed(MISSING))?;
        if profile.id != id {
            return Err(MeetingError::request_failed("API 配置 ID 不可更改"));
        }
        profile.validate()?;
        *current = profile;
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        let index = self
            .profiles
            .iter()
            .position(|profile| profile.id == id)
            .ok_or_else(|| MeetingError::request_failed(MISSING))?;
        if self.profiles.len() == 1 {
            return Err(MeetingError::request_failed(REQUIRED));
        }
        self.profiles.remove(index);
        if self.selected_id == id {
            self.selected_id.clone_from(&self.profiles[0].id);
        }
        Ok(())
    }
}
