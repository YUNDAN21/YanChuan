use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lc_meetings::{ApiProfile, PromptTemplate, validate_api_url};
use lc_service::{
    CaptionSettings, Closed, ConfigureChat, ConfigureModels, Hello, InputSelection, MeetingData,
    ModelSettings, QueryApiModels, Result, ServiceError, ServiceFacade, Snapshot, StartSession,
    SubtitleSplit,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::params::{optional_param, read_param, required_param};

const API_PROTOCOLS: &[&str] = &["chat_completions", "responses", "anthropic"];
const INVALID_API_PROTOCOL: &str = "不支持的总结 API 协议";
const REASONING_EFFORTS: &[&str] = &["default", "none", "low", "medium", "high", "xhigh", "max"];

pub struct Router<'a> {
    service: &'a dyn ServiceFacade,
}

impl<'a> Router<'a> {
    pub fn new(service: &'a dyn ServiceFacade) -> Self {
        Self { service }
    }

    pub fn dispatch(&self, method: &str, p: &Map<String, Value>) -> Result<Value> {
        let service = self.service;
        let required = |name| required_param(p, name);
        // Opening, starting and meeting operations share the serial dispatcher.
        // Only explicitly addressed stop/cancel can run alongside it.
        if matches!(
            method,
            "meetings.content"
                | "meetings.rename"
                | "chat.send"
                | "chat.list"
                | "chat.usage"
                | "summary.request"
                | "meetings.export"
        ) && let Some(id) = p.get("meeting_id")
        {
            service.check_meeting_id(text(id, "会议已切换，请重新操作")?)?;
        }
        match method {
            "hello" => {
                let configuration = service.configuration()?;
                let snapshot = service.snapshot()?;
                check_snapshot(&snapshot)?;
                let mut hello = encode(Hello {
                    protocol: 1,
                    configuration,
                    snapshot,
                })?;
                hello["speakers"] = Value::Bool(true);
                hello["playback"] = Value::Bool(true);
                Ok(hello)
            }
            "snapshot" => {
                let snapshot = service.snapshot()?;
                check_snapshot(&snapshot)?;
                encode(snapshot)
            }
            "devices.list" => encode(service.devices()?),
            "session.start" => encode(service.start(start_request(p)?)?),
            "session.source" => {
                let source = required("source")?;
                let session = required("session_id")?;
                let source = choice(source, &["system", "microphone", "both"], "不支持的音源")?;
                let session = nullable_text(session, "会议已切换，请重新选择音源")?;
                encode(service.set_source(source, session)?)
            }
            "session.stop" => {
                let cancel = p.get("cancel").is_some_and(truthy);
                match p.get("session_id") {
                    Some(id) => success(service.stop_session(text(id, "会话已切换")?, cancel)),
                    None => success(service.stop(cancel)),
                }
            }
            "meetings.list" => encode(service.list_meetings()?),
            "meetings.open" => {
                let meeting = service.open_meeting(path(required("directory")?)?)?;
                check_meeting(&meeting)?;
                if p.get("event_only") == Some(&Value::Bool(true)) {
                    Ok(
                        serde_json::json!({"directory":meeting.directory,"metadata":meeting.metadata}),
                    )
                } else {
                    encode(meeting)
                }
            }
            "transcript.review" => {
                let id = text(required("meeting_id")?, "会议编号无效")?;
                let entry = required("entry_id")?
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| ServiceError::request_failed("转写编号无效。"))?;
                encode(service.review_text(id, entry)?)
            }
            "transcript.segments" => {
                let id = text(required("meeting_id")?, "会议编号无效")?;
                let invalid = || ServiceError::request_failed("分段参数无效。");
                let edit = p
                    .get("edit")
                    .map(|v| serde_json::from_value(v.clone()).map_err(|_| invalid()))
                    .transpose()?;
                let entry = p
                    .get("entry_id")
                    .map(|v| v.as_i64().filter(|n| *n > 0).ok_or_else(invalid))
                    .transpose()?;
                service.transcript_segments(id, entry, edit)
            }
            "transcript.edit" => {
                let id = text(required("meeting_id")?, "会议编号无效")?;
                let edit = serde_json::from_value(required("edit")?.clone())
                    .map_err(|_| ServiceError::request_failed("转写更正格式无效。"))?;
                encode(service.edit_text(id, edit)?)
            }
            "speakers.analyze"
            | "speakers.cancel"
            | "speakers.correct"
            | "voiceprints.list"
            | "voiceprints.configure"
            | "voiceprints.download"
            | "voiceprints.recordings"
            | "voiceprints.excerpts"
            | "voiceprints.recommendations"
            | "voiceprints.preview"
            | "voiceprints.release"
            | "voiceprints.add"
            | "voiceprints.enroll"
            | "voiceprints.forget"
            | "voiceprints.rename"
            | "voiceprints.undo"
            | "voiceprints.clip" => service.voice_action(method, p),
            "speakers.update" => {
                let id = text(required("meeting_id")?, "会议编号无效")?;
                let edit = serde_json::from_value(required("settings")?.clone())
                    .map_err(|_| ServiceError::request_failed("发言人设置无效。"))?;
                encode(service.update_speakers(id, edit)?)
            }
            "meetings.rename" => {
                let title = strip_field(required("title")?)?;
                encode(service.rename_meeting(title)?)
            }
            "meetings.delete" => encode(service.delete_meeting(path(required("directory")?)?)?),
            "meetings.content" => {
                let kind = p
                    .get("kind")
                    .map_or(Ok("all"), |value| enum_text(value, "不支持的会议内容类型"))?;
                encode(service.meeting_content(kind)?)
            }
            "meetings.export" => encode(service.export_meeting()?),
            "schedule.set" => {
                let minutes = required("minutes")?;
                let automatic = required("automatic")?;
                let minutes = integer_in_range(
                    minutes,
                    1,
                    120,
                    "总结间隔须为整数分钟",
                    "自动总结间隔须为 1–120 分钟",
                )?;
                success(service.configure_schedule(minutes, truthy(automatic)))
            }
            "configuration.get" => encode(service.configuration()?),
            "recordings.read" => {
                let invalid = || ServiceError::request_failed("录音范围无效。");
                service.recording_track(
                    text(required("meeting_id")?, "请先打开会议。")?,
                    required("offset")?.as_u64().ok_or_else(invalid)?,
                    required("length")?.as_u64().ok_or_else(invalid)?,
                    p.get("track")
                        .map(|v| choice(v, &["mix", "microphone", "system"], "音源无效"))
                        .transpose()?
                        .unwrap_or("mix"),
                )
            }
            "recordings.preview" | "recordings.configure" => {
                let mode = choice(
                    required("mode")?,
                    &["none", "recent", "all"],
                    "不支持的录音保留方式",
                )?;
                let message = "录音保留数量须为 1–999 的整数";
                let count = p.get("count").map_or(Ok(10), |value| {
                    integer_in_range(value, 1, 999, message, message)
                })?;
                if method == "recordings.preview" {
                    encode(service.preview_recording_retention(mode, count)?)
                } else {
                    let confirmation = p.get("confirmation").and_then(|value| {
                        // A non-string can never equal the current token. As with a null
                        // confirmation, the service decides whether deletion needs approval.
                        value.as_str()
                    });
                    let quality = p
                        .get("kbps")
                        .map(|v| {
                            v.as_u64()
                                .and_then(|v| u32::try_from(v).ok())
                                .filter(|v| lc_service::config::supported_recording_kbps(*v))
                                .ok_or_else(|| ServiceError::request_failed("请选择录音音质。"))
                        })
                        .transpose()?;
                    encode(service.configure_recording_quality(
                        mode,
                        count,
                        confirmation,
                        quality,
                    )?)
                }
            }
            "models.list" => encode(service.model_inventory()?),
            "models.configure" if p.get("require_ready").and_then(Value::as_bool) == Some(true) => {
                encode(service.configure_ready_models(model_request(p)?)?)
            }
            "models.configure" => encode(service.configure_models(model_request(p)?)?),
            "models.download" if p.contains_key("selected_model") => {
                encode(service.download_selection(model_request(p)?)?)
            }
            "models.download" => encode(service.download_models()?),
            "models.cancel" => {
                let target = choice(
                    required("target")?,
                    &["recognition", "speakers"],
                    "下载目标无效",
                )?;
                let generation = required("generation")?
                    .as_u64()
                    .ok_or_else(|| ServiceError::request_failed("下载任务已变化"))?;
                success(service.cancel_download(target, generation))
            }
            "profiles.save" => {
                let values = required("profiles")?;
                let selected_id = required("selected_id")?;
                let profiles = object_list(
                    values,
                    "livecaptions_meetings.profiles.ApiProfile",
                    api_profile,
                )?;
                let (index, selected_id) = selected_entry(
                    profiles.iter().map(|profile| profile.id.as_str()),
                    selected_id,
                    "至少保留一个 API 配置",
                    "API 配置 ID 不能重复",
                    "API 配置不存在",
                )?;
                // Only the selected profile is used to create an inference client.
                if let Value::Array(items) = values {
                    let fields = items[index].as_object().expect("profiles already bound");
                    check_selected_profile_types(&profiles[index], fields)?;
                }
                success(service.set_api_profiles(profiles, selected_id))
            }
            "profiles.select" => {
                success(service.select_api_profile(text(required("id")?, "API 配置不存在")?))
            }
            "profiles.models" => {
                let base_url = required("base_url")?;
                let key_message = "API 密钥包含无效字符，请重新填写。";
                let api_key = default_text(p, "api_key", "", key_message)?;
                if !api_key.bytes().all(|byte| (32..=126).contains(&byte)) {
                    return Err(ServiceError::request_failed(key_message));
                }
                let base_url = strip_field(base_url)?;
                validate_api_url(base_url)?;
                let protocol = default_choice(
                    p,
                    "protocol",
                    "chat_completions",
                    API_PROTOCOLS,
                    INVALID_API_PROTOCOL,
                )?;
                encode(service.api_models(QueryApiModels {
                    base_url: base_url.into(),
                    api_key: api_key.into(),
                    protocol: protocol.into(),
                })?)
            }
            "templates.save" => {
                let values = required("templates")?;
                let selected_id = required("selected_id")?;
                let templates = object_list(
                    values,
                    "livecaptions_meetings.templates.PromptTemplate",
                    prompt_template,
                )?;
                let (_, selected_id) = selected_entry(
                    templates.iter().map(|template| template.id.as_str()),
                    selected_id,
                    "至少保留一个提示词模板",
                    "提示词模板 ID 不能重复",
                    "提示词模板不存在",
                )?;
                success(service.set_templates(templates, selected_id))
            }
            "templates.defaults" => encode(service.default_templates()?),
            "appearance.set" => success(service.set_appearance(choice(
                required("mode")?,
                &["light", "dark"],
                "外观模式须为 light 或 dark",
            )?)),
            "lexicon.book" => encode(service.lexicon_book()?),
            "lexicon.saveBook" => {
                let book = serde_json::from_value(required("book")?.clone())
                    .map_err(|_| ServiceError::request_failed("词库备份格式无效。"))?;
                encode(service.save_lexicon_book(book)?)
            }
            "lexicon.get" => encode(service.lexicon()?),
            "lexicon.save" => {
                let settings = serde_json::from_value(required("lexicon")?.clone())
                    .map_err(|_| ServiceError::request_failed("词库格式无效。"))?;
                success(service.save_lexicon(settings))
            }
            "lexicon.review" => encode(
                service.corrections(
                    p.get("meeting_id")
                        .map(|v| text(v, "会议编号无效"))
                        .transpose()?,
                )?,
            ),
            "window.configure" => success(service.configure_window(read_param(
                required("close_to_tray")?,
                Value::as_bool,
                "关闭后保留在托盘须为布尔值",
            )?)),
            "captions.configure" => {
                success(service.configure_captions(CaptionSettings::from_fields(p.clone())?))
            }
            "captions.watch" => encode(service.watch_captions(read_param(
                required("enabled")?,
                Value::as_bool,
                "字幕窗口状态须为布尔值",
            )?)?),
            "chat.configure" => success(service.configure_chat(chat_request(p)?)),
            "subtitle.split" => encode(service.split_subtitle(subtitle_request(p)?)?),
            "summary.request" => encode(service.summary_request()?),
            "chat.list" => service.chat_list(),
            "chat.usage" => {
                service.chat_usage(p.get("question").unwrap_or(&Value::String(String::new())))
            }
            "chat.send" => service.chat_send(required("question")?),
            "chat.compress" => service.chat_compress(required("meeting_id")?),
            "chat.context.reset" => service.chat_context_reset(required("meeting_id")?),
            "chat.cancel" => {
                if p.get("request_id")
                    .is_some_and(|id| id.as_str().is_none_or(|s| s.trim().is_empty()))
                {
                    return Err(ServiceError::request_failed("问答请求编号无效"));
                }
                if let Some(id) = p.get("meeting_id") {
                    encode(service.chat_cancel_request(
                        text(id, "会议已切换")?,
                        text(required("request_id")?, "问答已结束")?,
                    )?)
                } else {
                    encode(service.chat_cancel(p.get("request_id").unwrap_or(&Value::Null))?)
                }
            }
            "profiles.agent_version" => {
                let connection = required("connection")?;
                let executable = Value::String(String::new());
                encode(
                    service
                        .agent_version(connection, p.get("executable").unwrap_or(&executable))?,
                )
            }
            "profiles.agent_catalog" => {
                let connection = required("connection")?;
                let executable = Value::String(String::new());
                service.agent_catalog(
                    connection,
                    p.get("executable").unwrap_or(&executable),
                    p.get("include_models").unwrap_or(&Value::Bool(true)),
                )
            }
            "shutdown" => {
                service.cancel_api_queries();
                service.close()?;
                encode(Closed { closed: true })
            }
            _ => {
                if let Some(action) = method.strip_prefix("notes.") {
                    return service.note_call(action, p);
                }
                Err(ServiceError::request_failed("不支持的接口方法"))
            }
        }
    }
}

fn success(result: Result<()>) -> Result<Value> {
    result.map(|()| Value::Bool(true))
}

fn encode(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| ServiceError::request_failed("无法序列化响应"))
}

fn check_snapshot(snapshot: &Snapshot) -> Result<()> {
    if let Some(meeting) = &snapshot.meeting {
        check_meeting(meeting)?;
    }
    check_finite(
        snapshot
            .captions
            .iter()
            .chain(&snapshot.pending)
            .map(|entry| entry.start_seconds)
            .chain(
                snapshot
                    .translation_units
                    .iter()
                    .map(|unit| unit.start_seconds),
            )
            .chain(
                snapshot
                    .translations
                    .iter()
                    .map(|translation| translation.start_seconds),
            ),
    )
}

fn check_meeting(meeting: &MeetingData) -> Result<()> {
    check_finite(
        meeting
            .entries
            .iter()
            .flat_map(|row| [row.start_seconds, row.end_seconds])
            .chain(
                meeting
                    .summaries
                    .iter()
                    .flat_map(|row| [row.start_seconds, row.end_seconds]),
            ),
    )
}

fn check_finite(values: impl IntoIterator<Item = f64>) -> Result<()> {
    if values.into_iter().all(f64::is_finite) {
        Ok(())
    } else {
        Err(ServiceError::request_failed(
            "Out of range float values are not JSON compliant",
        ))
    }
}

fn text<'a>(value: &'a Value, message: &str) -> Result<&'a str> {
    read_param(value, Value::as_str, message)
}

fn nullable_text<'a>(value: &'a Value, message: &str) -> Result<Option<&'a str>> {
    if value.is_null() {
        Ok(None)
    } else {
        text(value, message).map(Some)
    }
}

fn default_text<'a>(
    p: &'a Map<String, Value>,
    key: &str,
    default: &'a str,
    message: &str,
) -> Result<&'a str> {
    Ok(optional_param(p, key, Value::as_str, message)?.unwrap_or(default))
}

fn optional_text<'a>(
    p: &'a Map<String, Value>,
    key: &str,
    message: &str,
) -> Result<Option<&'a str>> {
    nullable_text(p.get(key).unwrap_or(&Value::Null), message)
}

fn python_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.as_str().contains(['.', 'e', 'E']) => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn enum_text<'a>(value: &'a Value, message: &str) -> Result<&'a str> {
    if value.is_array() || value.is_object() {
        return Err(ServiceError::request_failed(format!(
            "unhashable type: '{}'",
            python_type(value)
        )));
    }
    text(value, message)
}

fn choice<'a>(value: &'a Value, choices: &[&str], message: &str) -> Result<&'a str> {
    let value = enum_text(value, message)?;
    if choices.contains(&value) {
        Ok(value)
    } else {
        Err(ServiceError::request_failed(message))
    }
}

fn default_choice<'a>(
    p: &'a Map<String, Value>,
    key: &str,
    default: &'a str,
    choices: &[&str],
    message: &str,
) -> Result<&'a str> {
    p.get(key)
        .map_or(Ok(default), |value| choice(value, choices, message))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_none_or(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn integer_in_range(
    value: &Value,
    min: i64,
    max: i64,
    type_error: &str,
    range_error: &str,
) -> Result<i64> {
    if python_type(value) != "int" {
        return Err(ServiceError::request_failed(type_error));
    }
    value
        .as_i64()
        .filter(|integer| (min..=max).contains(integer))
        .ok_or_else(|| ServiceError::request_failed(range_error))
}

fn path(value: &Value) -> Result<&Path> {
    value.as_str().map(Path::new).ok_or_else(|| {
        ServiceError::request_failed(format!(
            "argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{}'",
            python_type(value),
        ))
    })
}

fn optional_path(p: &Map<String, Value>, key: &str) -> Result<Option<PathBuf>> {
    p.get(key)
        .filter(|value| !value.is_null())
        .map(|value| path(value).map(Path::to_path_buf))
        .transpose()
}

fn constructor_keys(
    object: &Map<String, Value>,
    constructor: &str,
    keys: &[&str],
    required: &[&str],
) -> Result<()> {
    if let Some(key) = object.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(ServiceError::request_failed(format!(
            "{constructor}.__init__() got an unexpected keyword argument '{key}'",
        )));
    }
    let missing: Vec<_> = required
        .iter()
        .filter(|key| !object.contains_key(**key))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let names = match missing.as_slice() {
        [only] => format!("'{only}'"),
        [first, last] => format!("'{first}' and '{last}'"),
        [first, second, last] => format!("'{first}', '{second}', and '{last}'"),
        _ => unreachable!("constructors here have at most three required fields"),
    };
    let count = missing.len();
    let plural = if count == 1 { "" } else { "s" };
    Err(ServiceError::request_failed(format!(
        "{constructor}.__init__() missing {count} required positional argument{plural}: {names}",
    )))
}

fn constructor_object<'a>(value: &'a Value, class: &str) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| not_a_mapping(class, python_type(value)))
}

fn not_a_mapping(class: &str, value_type: &str) -> ServiceError {
    ServiceError::request_failed(format!(
        "{class}() argument after ** must be a mapping, not {value_type}"
    ))
}

fn start_request(p: &Map<String, Value>) -> Result<StartSession> {
    let defaults = InputSelection::default();
    let fields = if let Some(value) = p.get("selection") {
        let fields = constructor_object(value, "livecaptions_service.runtime.InputSelection")?;
        constructor_keys(
            fields,
            "InputSelection",
            &["source", "microphone_id", "system_id", "language"],
            &[],
        )?;
        Some(fields)
    } else {
        None
    };
    let source = fields.map_or(Ok(defaults.source.as_str()), |fields| {
        default_choice(
            fields,
            "source",
            &defaults.source,
            &["system", "microphone", "both"],
            "不支持的音源",
        )
    })?;
    let language = fields.map_or(Ok(defaults.language.as_str()), |fields| {
        default_choice(
            fields,
            "language",
            &defaults.language,
            &["auto", "zh", "ja", "en"],
            "不支持的语言",
        )
    })?;
    let mode = default_choice(
        p,
        "mode",
        "meeting",
        &["meeting", "captions", "file"],
        "不支持的任务类型",
    )?;
    let file = p.get("file").unwrap_or(&Value::Null);
    let file = if mode == "file" {
        Some(path(file)?.to_path_buf())
    } else if file.is_null() {
        None
    } else {
        return Err(ServiceError::request_failed("文件输入须使用 file 任务类型"));
    };
    let title = match p.get("title") {
        Some(title) if mode != "captions" => strip_field(title)?,
        _ => "",
    };
    let selected_device = |key| {
        if mode == "file" {
            return None;
        }
        match fields.and_then(|item| item.get(key)) {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => (!id.is_empty()).then(|| id.clone()),
            // WASAPI IDs come from NUL-terminated strings. This value cannot match
            // an endpoint, so capture reports the usual asynchronous device error.
            Some(_) => Some("\0".into()),
        }
    };
    let resume = p
        .get("resume")
        .map(|value| {
            serde_json::from_value(value.clone())
                .map_err(|_| ServiceError::request_failed("继续转写需要会议和已提交断点"))
        })
        .transpose()?;
    let participants = p
        .get("participants")
        .map(|value| {
            serde_json::from_value(value.clone())
                .map_err(|_| ServiceError::request_failed("参会人名单须为姓名列表。"))
        })
        .transpose()?;
    Ok(StartSession {
        participants,
        resume,
        mode: mode.into(),
        title: title.into(),
        selection: InputSelection {
            source: source.into(),
            microphone_id: selected_device("microphone_id"),
            system_id: selected_device("system_id"),
            language: language.into(),
        },
        file,
    })
}

fn model_request(p: &Map<String, Value>) -> Result<ConfigureModels> {
    let selected_model = required_param(p, "selected_model")?;
    let device = optional_text(p, "device", "推理设备须为 cpu、vulkan 或 VulkanN")?;
    let mut settings = ModelSettings::default();
    if let Some(device) = device {
        settings.device = device.into();
    }
    // Let the service run its state guards for every representable DTO. If a
    // field cannot be bound, the prefix may already carry a parameter error.
    let earlier_error =
        |settings: &ModelSettings, binding| settings.validate().err().unwrap_or(binding);
    settings.selected_model = text(selected_model, "未知模型")
        .map_err(|binding| earlier_error(&settings, binding))?
        .into();
    settings.source = p
        .get("source")
        .map_or(Ok("huggingface"), |value| {
            enum_text(value, "不支持的模型下载源")
        })
        .map_err(|binding| earlier_error(&settings, binding))?
        .into();
    settings.directory =
        optional_path(p, "directory").map_err(|binding| earlier_error(&settings, binding))?;
    settings.model_file =
        optional_path(p, "model_file").map_err(|binding| earlier_error(&settings, binding))?;
    Ok(ConfigureModels {
        selected_model: settings.selected_model,
        source: settings.source,
        directory: settings.directory,
        model_file: settings.model_file,
        device: device.map(str::to_owned),
    })
}

fn selected_entry<'a, 'b>(
    ids: impl Iterator<Item = &'a str>,
    selected: &'b Value,
    empty: &str,
    duplicate: &str,
    missing: &str,
) -> Result<(usize, &'b str)> {
    let mut seen = BTreeSet::new();
    let mut selected_entry = None;
    for (index, id) in ids.enumerate() {
        if !seen.insert(id) {
            return Err(ServiceError::request_failed(duplicate));
        }
        if let Some(selected) = selected.as_str()
            && selected == id
        {
            selected_entry = Some((index, selected));
        }
    }
    if seen.is_empty() {
        return Err(ServiceError::request_failed(empty));
    }
    selected_entry.ok_or_else(|| ServiceError::request_failed(missing))
}

fn object_list<T>(
    value: &Value,
    class: &str,
    convert: impl Fn(&Map<String, Value>) -> Result<T>,
) -> Result<Vec<T>> {
    match value {
        Value::Array(values) => values
            .iter()
            .map(|item| convert(constructor_object(item, class)?))
            .collect(),
        Value::Object(object) if object.is_empty() => Ok(Vec::new()),
        Value::String(text) if text.is_empty() => Ok(Vec::new()),
        Value::Object(_) | Value::String(_) => Err(not_a_mapping(class, "str")),
        _ => Err(ServiceError::request_failed(format!(
            "'{}' object is not iterable",
            python_type(value)
        ))),
    }
}

fn strip_field(value: &Value) -> Result<&str> {
    value.as_str().ok_or_else(|| {
        ServiceError::request_failed(format!(
            "'{}' object has no attribute 'strip'",
            python_type(value),
        ))
    })
}

fn api_profile(p: &Map<String, Value>) -> Result<ApiProfile> {
    constructor_keys(
        p,
        "ApiProfile",
        &[
            "id",
            "name",
            "base_url",
            "model",
            "api_key",
            "protocol",
            "connection",
            "executable",
        ],
        &["id", "name"],
    )?;
    let id = strip_field(&p["id"])?;
    if lc_pycompat::strip(id).is_empty() {
        return Err(ServiceError::request_failed("API 配置名称不能为空"));
    }
    let name = strip_field(&p["name"])?;
    if lc_pycompat::strip(name).is_empty() {
        return Err(ServiceError::request_failed("API 配置名称不能为空"));
    }
    let connection = default_choice(
        p,
        "connection",
        "http",
        &["http", "codex", "agy"],
        "不支持的 AI 连接方式",
    )?;
    let draft_text = |key, default: &str| match p.get(key) {
        None => Some(default.to_owned()),
        Some(Value::Null) => None,
        Some(value) => Some(value.as_str().unwrap_or_default().to_owned()),
    };
    let (base_url, protocol) = if connection == "http" {
        let base_url = p.get("base_url").map_or(Ok(""), strip_field)?;
        validate_api_url(base_url)?;
        let protocol = default_choice(
            p,
            "protocol",
            "chat_completions",
            API_PROTOCOLS,
            INVALID_API_PROTOCOL,
        )?;
        (Some(base_url.into()), Some(protocol.into()))
    } else {
        (
            draft_text("base_url", ""),
            draft_text("protocol", "chat_completions"),
        )
    };
    Ok(ApiProfile {
        id: id.into(),
        name: name.into(),
        base_url,
        model: draft_text("model", ""),
        api_key: draft_text("api_key", ""),
        protocol,
        connection: connection.into(),
        executable: draft_text("executable", ""),
    })
}

fn check_selected_profile_types(profile: &ApiProfile, fields: &Map<String, Value>) -> Result<()> {
    if profile.connection == "http" {
        let model = fields.get("model").map_or(Ok(""), strip_field)?;
        if !lc_pycompat::strip(model).is_empty()
            && let Some(key) = fields.get("api_key")
        {
            strip_field(key)?;
        }
    } else if ["model", "executable"]
        .iter()
        .any(|field| fields.get(*field).is_some_and(|value| !value.is_string()))
    {
        return Err(ServiceError::request_failed("本地 Agent 路径或模型无效"));
    }
    Ok(())
}

fn prompt_template(p: &Map<String, Value>) -> Result<PromptTemplate> {
    constructor_keys(
        p,
        "PromptTemplate",
        &["id", "name", "prompt"],
        &["id", "name", "prompt"],
    )?;
    let id = strip_field(&p["id"])?;
    if lc_pycompat::strip(id).is_empty() {
        return Err(ServiceError::request_failed("模板名称不能为空"));
    }
    let name = strip_field(&p["name"])?;
    if lc_pycompat::strip(name).is_empty() {
        return Err(ServiceError::request_failed("模板名称不能为空"));
    }
    let prompt = strip_field(&p["prompt"])?;
    if lc_pycompat::strip(prompt).is_empty() {
        return Err(ServiceError::request_failed("总结提示词不能为空"));
    }
    let template = PromptTemplate {
        id: id.into(),
        name: name.into(),
        prompt: prompt.into(),
    };
    template.validate()?;
    Ok(template)
}

fn chat_request(p: &Map<String, Value>) -> Result<ConfigureChat> {
    let api_profile_id = p
        .get("api_profile_id")
        .filter(|value| truthy(value))
        .map(|value| text(value, "请选择已有的聊天 API 配置"))
        .transpose()?;
    let model = optional_text(p, "model", "问答模型名称无效")?.map(lc_pycompat::strip);
    let earlier_model_error = |binding| {
        if model.is_some_and(|model| model.chars().count() > 1024) {
            ServiceError::request_failed("问答模型名称无效")
        } else {
            binding
        }
    };
    let reasoning_effort = p
        .get("reasoning_effort")
        .filter(|value| !value.is_null())
        .map(|value| enum_text(value, "不支持的思考强度"))
        .transpose()
        .map_err(earlier_model_error)?;
    let context_tokens = p
        .get("context_tokens")
        .filter(|value| !value.is_null())
        .map(|value| {
            read_param(
                value,
                Value::as_i64,
                "聊天上下文容量须为至少 8192 的整数 token 数",
            )
        })
        .transpose()
        .map_err(|binding| {
            let binding =
                if reasoning_effort.is_some_and(|effort| !REASONING_EFFORTS.contains(&effort)) {
                    ServiceError::request_failed("不支持的思考强度")
                } else {
                    binding
                };
            earlier_model_error(binding)
        })?;
    Ok(ConfigureChat {
        api_profile_id: api_profile_id.map(str::to_owned),
        context_tokens,
        model: model.map(str::to_owned),
        reasoning_effort: reasoning_effort.map(str::to_owned),
    })
}

fn subtitle_request(p: &Map<String, Value>) -> Result<SubtitleSplit> {
    let value = required_param(p, "text")?;
    let width = required_param(p, "width")?;
    let width = width
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(|| ServiceError::new("invalid_options", "字幕可用宽度必须为有限正数。"))?;
    let text = strip_field(value)?;
    let mut glyph_widths = std::collections::BTreeMap::new();
    if width > 0.0
        && !lc_pycompat::strip(text).is_empty()
        && let Some(value) = p.get("glyph_widths")
    {
        let values = value.as_object().ok_or_else(|| {
            ServiceError::request_failed(format!(
                "'{}' object has no attribute 'get'",
                python_type(value),
            ))
        })?;
        for (key, value) in values {
            let mut chars = key.chars();
            if let (Some(character), None) = (chars.next(), chars.next())
                && text.contains(character)
            {
                let number = value
                    .as_f64()
                    .filter(|number| number.is_finite())
                    .ok_or_else(|| {
                        ServiceError::request_failed(format!(
                            "unsupported operand type(s) for +: 'int' and '{}'",
                            python_type(value)
                        ))
                    })?;
                glyph_widths.insert(character, number);
            }
        }
    }
    Ok(SubtitleSplit {
        text: text.into(),
        width,
        glyph_widths,
    })
}
