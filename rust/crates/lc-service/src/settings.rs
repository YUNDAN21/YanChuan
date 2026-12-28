use std::path::Path;
use std::time::Duration;

use lc_meetings::PromptTemplate;
use lc_meetings::client::InferenceSettings;
use lc_meetings::local_agent::LocalAgentSettings;
use lc_meetings::templates::SUMMARY_SYSTEM_PROMPT;
use serde_json::{Map, Value};

use crate::{
    AppearanceSettings, CaptionSettings, Configuration, MeetingSettings, Result, ServiceError,
};

pub(crate) struct Settings {
    pub meeting: MeetingSettings,
    pub appearance: AppearanceSettings,
    pub captions: CaptionSettings,
}

impl Settings {
    pub fn load(data: &Path) -> Result<Self> {
        Ok(Self {
            meeting: MeetingSettings::load(&data.join("meeting-settings.json"))?,
            appearance: AppearanceSettings::load(&data.join("meeting-appearance.json"))?,
            captions: CaptionSettings::load(&data.join("caption-settings.json"))?,
        })
    }

    pub fn configuration(&self, meetings: &Path) -> Configuration {
        self.meeting
            .configuration(&self.appearance, &self.captions, meetings.to_owned())
    }

    pub fn credentials(&self) -> Vec<String> {
        self.meeting
            .api_profiles
            .iter()
            .filter_map(|profile| profile.api_key.as_ref().filter(|key| !key.is_empty()))
            .cloned()
            .collect()
    }
}

pub(crate) fn redact(mut message: String, credentials: &[String]) -> String {
    for key in credentials {
        message = message.replace(key, "[redacted]");
    }
    message
}

impl MeetingSettings {
    pub fn summary_settings(&self) -> Result<InferenceSettings> {
        Ok(self.profile_library()?.selected().inference_settings(
            &self.summary_prompt,
            "default",
            Duration::from_secs(90),
        )?)
    }

    pub fn chat_settings(&self, system_prompt: &str) -> Result<(String, InferenceSettings)> {
        let id = self
            .chat_api_profile
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(&self.selected_api_profile);
        let mut profile = self
            .api_profiles
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
            .ok_or_else(|| ServiceError::request_failed("聊天 API 已被删除，请重新选择"))?;
        if self
            .chat_model
            .as_ref()
            .is_some_and(|model| !model.is_empty())
        {
            profile.model.clone_from(&self.chat_model);
        }
        let settings = profile.inference_settings(
            system_prompt,
            self.chat_reasoning_effort.as_deref().unwrap_or_default(),
            Duration::from_secs(90),
        )?;
        Ok((id.to_owned(), settings))
    }
}

pub(crate) fn validate_summary(settings: &MeetingSettings) -> Result<()> {
    settings.summary_settings().map(|_| ())
}

pub(crate) fn default_templates() -> Vec<PromptTemplate> {
    lc_meetings::templates::default_prompt_templates()
}

pub(crate) fn agent_settings(connection: &Value, executable: &Value) -> Result<LocalAgentSettings> {
    let unsupported = || ServiceError::request_failed("不支持的本地 Agent");
    let agent = match connection {
        Value::Array(_) => return Err(ServiceError::request_failed("unhashable type: 'list'")),
        Value::Object(_) => return Err(ServiceError::request_failed("unhashable type: 'dict'")),
        Value::String(agent) if matches!(agent.as_str(), "codex" | "agy") => agent,
        _ => return Err(unsupported()),
    };
    let executable = executable
        .as_str()
        .ok_or_else(|| ServiceError::request_failed("本地 Agent 路径或模型无效"))?;
    Ok(LocalAgentSettings {
        agent: agent.clone(),
        executable: executable.to_owned(),
        model: String::new(),
        system_prompt: SUMMARY_SYSTEM_PROMPT.into(),
        reasoning_effort: "default".into(),
        timeout: Duration::from_secs(90),
    })
}

pub(crate) fn bind_note_call(action: &str, params: &Map<String, Value>) -> Result<()> {
    let (method, required, optional): (&str, &[&str], &[&str]) = match action {
        "tree" => ("tree", &[], &[]),
        "groups" => ("groups", &[], &[]),
        "group.create" => ("create_group", &["title"], &[]),
        "group.rename" => ("rename_group", &["group_id", "title"], &[]),
        "group.delete" => ("delete_group", &["group_id"], &[]),
        "meeting_group" => ("meeting_group", &["meeting_id"], &[]),
        "list" => ("list", &["group_id"], &[]),
        "create" => ("create", &["group_id"], &["title", "content"]),
        "update" => ("update", &["note_id", "title", "content"], &[]),
        "delete" => ("delete", &["note_id"], &[]),
        "from_chat" => ("from_chat", &["meeting_id", "request_id"], &[]),
        _ => return Err(ServiceError::request_failed("不支持的笔记操作")),
    };
    for key in params.keys().map(String::as_str) {
        if key == "self" {
            return Err(ServiceError::request_failed(format!(
                "NotesService.{method}() got multiple values for argument 'self'"
            )));
        }
        if !required.contains(&key) && !optional.contains(&key) {
            return Err(ServiceError::request_failed(format!(
                "NotesService.{method}() got an unexpected keyword argument '{key}'"
            )));
        }
    }
    let missing: Vec<_> = required
        .iter()
        .filter(|key| !params.contains_key(**key))
        .map(|key| format!("'{key}'"))
        .collect();
    let arguments = match missing.as_slice() {
        [] => return Ok(()),
        [one] => one.clone(),
        [first, last] => format!("{first} and {last}"),
        [first @ .., last] => format!("{}, and {last}", first.join(", ")),
    };
    let suffix = if missing.len() == 1 { "" } else { "s" };
    Err(ServiceError::request_failed(format!(
        "NotesService.{method}() missing {} required positional argument{suffix}: {arguments}",
        missing.len()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lc_meetings::meeting_agent::AGENT_PROMPT;

    #[test]
    fn meeting_inference_settings_select_and_override_profiles() {
        let mut settings = MeetingSettings::default();
        settings.api_profiles[0].model = Some("summary model".into());
        settings.api_profiles[0].api_key = Some("sk-test-fake-01".into());
        let mut chat = settings.api_profiles[0].clone();
        chat.id = "chat".into();
        chat.model = Some("chat model".into());
        settings.api_profiles.push(chat);
        let InferenceSettings::Http(summary) = settings.summary_settings().unwrap() else {
            panic!("HTTP expected")
        };
        assert_eq!(summary.system_prompt, settings.summary_prompt);
        assert_eq!(summary.reasoning_effort, "default");
        assert_eq!(summary.model, "summary model");
        assert_eq!(summary.timeout, Duration::from_secs(90));
        let (id, _) = settings.chat_settings(AGENT_PROMPT).unwrap();
        assert_eq!(id, settings.selected_api_profile);
        settings.chat_api_profile = Some("chat".into());
        settings.chat_model = Some("override".into());
        settings.chat_reasoning_effort = Some("high".into());
        let (id, InferenceSettings::Http(chat)) =
            settings.chat_settings("compression prompt").unwrap()
        else {
            panic!("HTTP expected")
        };
        assert_eq!(id, "chat");
        assert_eq!(chat.system_prompt, "compression prompt");
        assert_eq!(chat.model, "override");
        assert_eq!(chat.reasoning_effort, "high");
        assert_eq!(chat.timeout, Duration::from_secs(90));
        assert_eq!(
            settings.api_profiles[1].model.as_deref(),
            Some("chat model")
        );
        settings.chat_api_profile = Some("missing".into());
        assert_eq!(
            settings.chat_settings(AGENT_PROMPT).err().unwrap().message,
            "聊天 API 已被删除，请重新选择"
        );
    }
}
