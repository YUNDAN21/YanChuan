use std::path::{Path, PathBuf};

use lc_meetings::{ApiProfile, PromptTemplate};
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

pub(crate) fn validate_summary(settings: &MeetingSettings) -> Result<()> {
    let profile = settings.profile_library()?;
    let selected = profile.selected();
    selected.validate_for_inference("default")?;
    if lc_pycompat::strip(&settings.summary_prompt).is_empty() {
        let message = if selected.connection == "http" {
            "总结提示词不能为空"
        } else {
            "本地 Agent 需要有效的提示词和超时时间"
        };
        return Err(ServiceError::request_failed(message));
    }
    Ok(())
}

pub(crate) fn validate_chat(settings: &MeetingSettings) -> Result<()> {
    let id = settings
        .chat_api_profile
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or(&settings.selected_api_profile);
    let mut profile = settings
        .api_profiles
        .iter()
        .find(|profile| profile.id == id)
        .cloned()
        .ok_or_else(|| ServiceError::request_failed("聊天 API 已被删除，请重新选择"))?;
    if settings
        .chat_model
        .as_ref()
        .is_some_and(|model| !model.is_empty())
    {
        profile.model.clone_from(&settings.chat_model);
    }
    profile.validate_for_inference("default")?;
    Ok(profile.validate_for_inference(
        settings
            .chat_reasoning_effort
            .as_deref()
            .unwrap_or_default(),
    )?)
}

pub(crate) fn default_templates() -> Vec<PromptTemplate> {
    lc_meetings::templates::default_prompt_templates()
}

pub(crate) fn validate_agent(connection: &Value, executable: &Value) -> Result<()> {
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
    let profile = ApiProfile {
        id: String::new(),
        name: String::new(),
        base_url: Some(String::new()),
        model: Some(String::new()),
        api_key: Some(String::new()),
        protocol: Some(String::new()),
        connection: agent.clone(),
        executable: Some(executable.to_owned()),
    };
    profile.validate_for_inference("default")?;
    let name = if cfg!(windows) {
        format!("{agent}.exe")
    } else {
        agent.clone()
    };
    let requested = lc_pycompat::strip(executable);
    if !requested.is_empty() {
        let path = expand_home(requested);
        if path.is_absolute()
            && path.is_file()
            && (!cfg!(windows)
                || path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("exe")))
        {
            return Ok(());
        }
        return Err(ServiceError::request_failed(format!(
            "请选择有效的 {name} 完整路径"
        )));
    }
    if let Some(environment) = std::env::var_os("PATH")
        && std::env::split_paths(&environment)
            .any(|directory| directory.is_absolute() && directory.join(&name).is_file())
    {
        return Ok(());
    }
    if cfg!(windows) {
        if agent == "agy" {
            if std::env::var_os("LOCALAPPDATA")
                .is_some_and(|directory| PathBuf::from(directory).join("agy/bin/agy.exe").is_file())
            {
                return Ok(());
            }
        } else if std::env::var_os("APPDATA").is_some_and(|directory| {
            let npm = PathBuf::from(directory).join("npm/node_modules/@openai/codex");
            let dist = "vendor/x86_64-pc-windows-msvc/bin/codex.exe";
            npm.join(dist).is_file()
                || npm
                    .join("node_modules/@openai/codex-win32-x64")
                    .join(dist)
                    .is_file()
        }) {
            return Ok(());
        }
    }
    Err(ServiceError::request_failed(format!(
        "未找到 {name}，请在 AI 配置中填写命令行程序路径"
    )))
}

fn expand_home(value: &str) -> std::path::PathBuf {
    let suffix = value.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            value.strip_prefix("~\\")
        } else {
            None
        }
    });
    if let Some(home) = home_directory(std::env::var_os::<&str>) {
        if value == "~" {
            return home;
        }
        if let Some(suffix) = suffix {
            return home.join(suffix);
        }
    }
    value.into()
}

fn home_directory(var: impl Fn(&'static str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if cfg!(windows) {
        var("USERPROFILE").map(PathBuf::from).or_else(|| {
            let path = var("HOMEPATH")?;
            Some(PathBuf::from(var("HOMEDRIVE").unwrap_or_default()).join(path))
        })
    } else {
        var("HOME").map(PathBuf::from)
    }
}

pub(crate) fn bind_note_call(action: &str, params: &Map<String, Value>) -> Result<()> {
    let (method, required, optional): (&str, &[&str], &[&str]) = match action {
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

#[cfg(all(test, windows))]
mod tests {
    use super::home_directory;
    use std::path::Path;

    #[test]
    fn windows_home_uses_profile_then_drive_and_path() {
        let values = |name| match name {
            "HOMEDRIVE" => Some("Q:".into()),
            "HOMEPATH" => Some(r"\fixture home".into()),
            _ => None,
        };
        assert_eq!(
            home_directory(values).as_deref(),
            Some(Path::new(r"Q:\fixture home"))
        );
        assert_eq!(
            home_directory(|name| {
                if name == "USERPROFILE" {
                    Some(r"Q:\profile".into())
                } else {
                    values(name)
                }
            })
            .as_deref(),
            Some(Path::new(r"Q:\profile")),
        );
        assert!(home_directory(|name| (name == "HOMEDRIVE").then(|| "Q:".into())).is_none());
    }
}
