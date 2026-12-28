use std::collections::BTreeSet;
use std::time::Duration;

use lc_pycompat::strip;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::client::{InferenceSettings, SummarySettings};
use crate::local_agent::LocalAgentSettings;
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

    /// Assemble and validate the same settings used by summary, chat and translation clients.
    pub fn inference_settings(
        &self,
        system_prompt: &str,
        reasoning_effort: &str,
        timeout: Duration,
    ) -> Result<InferenceSettings> {
        // Python first builds the profile settings with default effort, then applies
        // the requested effort. Keep the same null-field and validation ordering.
        self.validate_for_inference("default")?;
        if self.connection == "http" {
            let settings = SummarySettings {
                base_url: require_text(self.base_url.as_deref())?.to_owned(),
                model: require_text(self.model.as_deref())?.to_owned(),
                api_key: require_text(self.api_key.as_deref())?.to_owned(),
                protocol: self.protocol.clone().unwrap_or_default(),
                system_prompt: system_prompt.to_owned(),
                reasoning_effort: reasoning_effort.to_owned(),
                timeout,
            };
            settings.validate()?;
            Ok(InferenceSettings::Http(settings))
        } else {
            let settings = LocalAgentSettings {
                agent: self.connection.clone(),
                executable: self.executable.clone().unwrap_or_default(),
                model: self.model.clone().unwrap_or_default(),
                system_prompt: system_prompt.to_owned(),
                reasoning_effort: "default".into(),
                timeout,
            };
            settings.validate()?;
            let settings = LocalAgentSettings {
                reasoning_effort: reasoning_effort.to_owned(),
                ..settings
            };
            settings.validate()?;
            Ok(InferenceSettings::LocalAgent(settings))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(connection: &str) -> ApiProfile {
        ApiProfile {
            id: "fixture".into(),
            name: "Fixture".into(),
            base_url: Some("http://127.0.0.1:1234/v1".into()),
            model: Some("fixture-model".into()),
            api_key: Some("sk-test-fake-01".into()),
            protocol: Some("responses".into()),
            connection: connection.into(),
            executable: Some("fixture-agent.exe".into()),
        }
    }

    #[test]
    fn inference_settings_for_http_and_local_agents() {
        let InferenceSettings::Http(settings) = profile("http")
            .inference_settings("translation prompt", "default", Duration::from_secs(25))
            .unwrap()
        else {
            panic!("HTTP variant expected")
        };
        assert_eq!(settings.timeout, Duration::from_secs(25));
        assert_eq!(settings.system_prompt, "translation prompt");
        assert_eq!(settings.protocol, "responses");
        assert_eq!(settings.model, "fixture-model");
        assert!(settings.api_key == "sk-test-fake-01");
        for agent in ["codex", "agy"] {
            let InferenceSettings::LocalAgent(settings) = profile(agent)
                .inference_settings("chat prompt", "high", Duration::from_secs(90))
                .unwrap()
            else {
                panic!("local agent variant expected")
            };
            assert_eq!(settings.agent, agent);
            assert_eq!(settings.executable, "fixture-agent.exe");
            assert_eq!(settings.model, "fixture-model");
            assert_eq!(settings.reasoning_effort, "high");
            assert_eq!(settings.system_prompt, "chat prompt");
            assert_eq!(settings.timeout, Duration::from_secs(90));
        }
    }

    #[test]
    fn inference_settings_validates_nulls_and_python_order() {
        let timeout = Duration::from_secs(90);
        let mut http = profile("http");
        http.model = None;
        assert_eq!(
            http.inference_settings("", "invalid", timeout)
                .err()
                .unwrap()
                .message,
            "'NoneType' object has no attribute 'strip'"
        );
        http.model = Some("fixture-model".into());
        assert_eq!(
            http.inference_settings("", "invalid", timeout)
                .err()
                .unwrap()
                .message,
            "总结提示词不能为空"
        );
        let mut agy = profile("agy");
        agy.executable = None;
        assert_eq!(
            agy.inference_settings("prompt", "none", timeout)
                .err()
                .unwrap()
                .message,
            "本地 Agent 路径或模型无效"
        );
        agy.executable = Some(String::new());
        assert_eq!(
            agy.inference_settings("prompt", "none", timeout)
                .err()
                .unwrap()
                .message,
            "Antigravity (agy) 不支持所选思考强度"
        );
    }
}
