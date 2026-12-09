use lc_backend::Router;
use lc_meetings::{ApiProfile, PromptTemplate};
use lc_service::{
    CaptionSettings, Result, ServiceError, ServiceFacade, StartSession, StartedSession,
    SubtitleSplit,
};
use serde_json::{Map, Value, json};

struct Routes;

impl ServiceFacade for Routes {
    fn start(&self, request: StartSession) -> Result<StartedSession> {
        assert_eq!(request, StartSession::default());
        Ok(StartedSession {
            session_id: "fixture".into(),
        })
    }

    fn configure_schedule(&self, minutes: i64, automatic: bool) -> Result<()> {
        assert_eq!(minutes, 5);
        assert!(automatic);
        Ok(())
    }

    fn configure_captions(&self, request: CaptionSettings) -> Result<()> {
        assert_eq!(
            request,
            CaptionSettings {
                enabled: false,
                api_profile_id: Some(String::new()),
                ..CaptionSettings::default()
            }
        );
        Ok(())
    }

    fn set_api_profiles(&self, profiles: Vec<ApiProfile>, selected_id: &str) -> Result<()> {
        assert_eq!(selected_id, "fixture");
        let [profile] = profiles.as_slice() else {
            panic!("expected one profile");
        };
        assert_eq!(profile.id, selected_id);
        assert_eq!(profile.name, "兼容配置");
        assert_eq!(profile.connection, "http");
        assert_eq!(profile.protocol.as_deref(), Some("chat_completions"));
        assert_eq!(profile.executable.as_deref(), Some(""));
        Ok(())
    }

    fn set_templates(&self, templates: Vec<PromptTemplate>, selected_id: &str) -> Result<()> {
        assert_eq!(selected_id, "fixture");
        assert_eq!(
            templates,
            [PromptTemplate {
                id: "fixture".into(),
                name: "模板".into(),
                prompt: "请整理".into()
            }]
        );
        Ok(())
    }

    fn watch_captions(&self, enabled: bool) -> Result<bool> {
        Ok(enabled)
    }

    fn split_subtitle(&self, request: SubtitleSplit) -> Result<Vec<String>> {
        assert_eq!(request.width, 42.0);
        assert_eq!(request.glyph_widths, [('片', 24.0), ('段', 12.5)].into());
        Ok(vec![request.text])
    }

    fn summary_request(&self) -> Result<bool> {
        Ok(false)
    }
    fn chat_list(&self) -> Result<Value> {
        Ok(json!({"meeting_id":null,"messages":[]}))
    }
    fn chat_usage(&self, question: &Value) -> Result<Value> {
        assert_eq!(question, "");
        Err(ServiceError::not_implemented())
    }
    fn chat_send(&self, question: &Value) -> Result<Value> {
        assert!(question.is_null());
        Err(ServiceError::request_failed("请先打开或开始会议"))
    }
    fn chat_compress(&self, meeting_id: &Value) -> Result<Value> {
        assert_eq!(meeting_id, &json!(["旧会议"]));
        Err(ServiceError::request_failed(
            "当前会议已切换，请重新打开上下文设置",
        ))
    }
    fn chat_context_reset(&self, meeting_id: &Value) -> Result<Value> {
        assert!(meeting_id.is_null());
        Err(ServiceError::request_failed(
            "当前会议已切换，请重新打开上下文设置",
        ))
    }
    fn chat_cancel(&self, request_id: &Value) -> Result<bool> {
        assert!(request_id.is_null());
        Ok(false)
    }
    fn note_call(&self, action: &str, params: &Map<String, Value>) -> Result<Value> {
        assert_eq!(action, "from_chat");
        assert_eq!(
            params,
            json!({"meeting_id":null,"request_id":["原值"]})
                .as_object()
                .unwrap()
        );
        Err(ServiceError::not_implemented())
    }
    fn redact(&self, message: &str) -> String {
        message.into()
    }
}

#[test]
fn request_binding_uses_python_defaults_and_typed_arguments() {
    let router = Router::new(&Routes);
    for (method, params, expected) in [
        ("session.start", json!({}), json!({"session_id":"fixture"})),
        (
            "session.start",
            json!({"selection":{"microphone_id":"","system_id":null}}),
            json!({"session_id":"fixture"}),
        ),
        (
            "schedule.set",
            json!({"minutes":5,"automatic":{"nonempty":false}}),
            Value::Bool(true),
        ),
        (
            "captions.configure",
            json!({"enabled":false,"api_profile_id":""}),
            Value::Bool(true),
        ),
        (
            "captions.watch",
            json!({"enabled":false}),
            Value::Bool(false),
        ),
        (
            "profiles.save",
            json!({"profiles":[{"id":"fixture","name":"兼容配置","base_url":"http://127.0.0.1/v1"}],"selected_id":"fixture"}),
            Value::Bool(true),
        ),
        (
            "templates.save",
            json!({"templates":[{"id":"fixture","name":"模板","prompt":"请整理"}],"selected_id":"fixture"}),
            Value::Bool(true),
        ),
        (
            "subtitle.split",
            json!({"text":"片段","width":42,"glyph_widths":{"片":24,"段":12.5,"片段":"ignored","别":null}}),
            json!(["片段"]),
        ),
    ] {
        assert_eq!(
            router
                .dispatch(method, params.as_object().unwrap())
                .unwrap(),
            expected,
            "{method}"
        );
    }
}

#[test]
fn missing_keys_and_parameter_errors_keep_python_messages_and_order() {
    let router = Router::new(&Routes);
    for (method, params, expected) in [
        ("session.source", json!({"source":null}), "'session_id'"),
        (
            "session.source",
            json!({"source":"bad","session_id":null}),
            "不支持的音源",
        ),
        (
            "session.start",
            json!({"mode":"bad","selection":{"source":"bad","language":"bad"}}),
            "不支持的音源",
        ),
        (
            "session.start",
            json!({"selection":{"unrecognized":1}}),
            "InputSelection.__init__() got an unexpected keyword argument 'unrecognized'",
        ),
        (
            "session.start",
            json!({"selection":null}),
            "livecaptions_service.runtime.InputSelection() argument after ** must be a mapping, not NoneType",
        ),
        ("schedule.set", json!({"minutes":true}), "'automatic'"),
        (
            "schedule.set",
            json!({"minutes":5.0,"automatic":false}),
            "总结间隔须为整数分钟",
        ),
        (
            "schedule.set",
            json!({"minutes":121,"automatic":false}),
            "自动总结间隔须为 1–120 分钟",
        ),
        (
            "recordings.preview",
            json!({"mode":false,"count":null}),
            "不支持的录音保留方式",
        ),
        (
            "recordings.preview",
            json!({"mode":"none","count":null}),
            "录音保留数量须为 1–999 的整数",
        ),
        (
            "recordings.configure",
            json!({"mode":"none","count":1.0}),
            "录音保留数量须为 1–999 的整数",
        ),
        (
            "captions.configure",
            json!({"display_mode":"bad","enabled":1,"unknown":null}),
            "CaptionSettings.__init__() got an unexpected keyword argument 'unknown'",
        ),
        (
            "captions.configure",
            json!({"display_mode":[],"target_language":"bad","enabled":1}),
            "unhashable type: 'list'",
        ),
        (
            "captions.configure",
            json!({"target_language":"bad","enabled":1}),
            "不支持的目标语言",
        ),
        (
            "captions.configure",
            json!({"enabled":1}),
            "自动翻译须为布尔值",
        ),
        (
            "captions.watch",
            json!({"enabled":null}),
            "字幕窗口状态须为布尔值",
        ),
        (
            "window.configure",
            json!({"close_to_tray":1}),
            "关闭后保留在托盘须为布尔值",
        ),
        (
            "chat.configure",
            json!({"context_tokens":true}),
            "聊天上下文容量须为至少 8192 的整数 token 数",
        ),
        (
            "chat.configure",
            json!({"model":1,"reasoning_effort":false}),
            "问答模型名称无效",
        ),
        ("profiles.save", json!({"profiles":null}), "'selected_id'"),
        (
            "profiles.save",
            json!({"profiles":[{}],"selected_id":"fixture"}),
            "ApiProfile.__init__() missing 2 required positional arguments: 'id' and 'name'",
        ),
        (
            "profiles.models",
            json!({"base_url":null,"api_key":false}),
            "API 密钥包含无效字符，请重新填写。",
        ),
        (
            "models.configure",
            json!({"selected_model":null,"device":true}),
            "推理设备须为 cpu、vulkan 或 VulkanN",
        ),
        (
            "templates.save",
            json!({"templates":[{}],"selected_id":"fixture"}),
            "PromptTemplate.__init__() missing 3 required positional arguments: 'id', 'name', and 'prompt'",
        ),
        ("subtitle.split", json!({"text":null}), "'width'"),
        (
            "recordings.preview",
            json!({"mode":"all","count":true}),
            "录音保留数量须为 1–999 的整数",
        ),
        (
            "recordings.preview",
            json!({"mode":"recent","count":1.5}),
            "录音保留数量须为 1–999 的整数",
        ),
    ] {
        assert_eq!(
            router
                .dispatch(method, params.as_object().unwrap())
                .unwrap_err(),
            ServiceError::request_failed(expected),
            "{method}",
        );
    }
}

#[test]
fn compound_parameters_follow_python_validation_order() {
    let router = Router::new(&Routes);
    for (method, params, message) in [
        (
            "meetings.content",
            json!({"kind":[]}),
            "unhashable type: 'list'",
        ),
        (
            "appearance.set",
            json!({"mode":{}}),
            "unhashable type: 'dict'",
        ),
        (
            "profiles.models",
            json!({"base_url":"http://127.0.0.1","protocol":[]}),
            "unhashable type: 'list'",
        ),
        (
            "profiles.models",
            json!({"base_url":"http://127.0.0.1:wrong","protocol":[]}),
            "总结 API 端口无效",
        ),
        (
            "models.configure",
            json!({"selected_model":"qwen-0.6b","source":{}}),
            "unhashable type: 'dict'",
        ),
        (
            "models.configure",
            json!({"selected_model":"unknown","source":{}}),
            "未知模型",
        ),
        (
            "models.configure",
            json!({"selected_model":"unknown","device":"bad","source":{}}),
            "推理设备须为 cpu、vulkan 或 VulkanN",
        ),
        (
            "models.configure",
            json!({"selected_model":"qwen-0.6b","directory":"relative","model_file":42}),
            "模型存放目录须为绝对路径",
        ),
        (
            "profiles.save",
            json!({"profiles":[],"selected_id":null}),
            "至少保留一个 API 配置",
        ),
        (
            "profiles.save",
            json!({"profiles":[{"id":"a","name":"a","connection":"codex"},{"id":"a","name":"b","connection":"agy"}],"selected_id":null}),
            "API 配置 ID 不能重复",
        ),
        (
            "profiles.save",
            json!({"profiles":[{"id":"a","name":"a","connection":"bad","base_url":null}],"selected_id":"a"}),
            "不支持的 AI 连接方式",
        ),
        (
            "profiles.save",
            json!({"profiles":[{"id":"a","name":"a","base_url":"invalid","model":null}],"selected_id":"a"}),
            "总结 API 地址无效，请填写不含密钥或查询参数的 HTTP(S) 地址",
        ),
        (
            "profiles.save",
            json!({"profiles":[{"id":"a","name":"a","base_url":"http://localhost","protocol":{}}],"selected_id":"a"}),
            "unhashable type: 'dict'",
        ),
        (
            "templates.save",
            json!({"templates":[],"selected_id":null}),
            "至少保留一个提示词模板",
        ),
        (
            "templates.save",
            json!({"templates":[{"id":"a","name":"a","prompt":"p"},{"id":"a","name":"b","prompt":"p"}],"selected_id":42}),
            "提示词模板 ID 不能重复",
        ),
        (
            "chat.configure",
            json!({"model":"问".repeat(1025),"reasoning_effort":[],"context_tokens":true}),
            "问答模型名称无效",
        ),
        (
            "chat.configure",
            json!({"reasoning_effort":"bad","context_tokens":true}),
            "不支持的思考强度",
        ),
        (
            "session.start",
            json!({"mode":"file","file":null}),
            "argument should be a str or an os.PathLike object where __fspath__ returns a str, not 'NoneType'",
        ),
    ] {
        assert_eq!(
            router
                .dispatch(method, params.as_object().unwrap())
                .unwrap_err(),
            ServiceError::request_failed(message),
            "{method}"
        );
    }
}

#[test]
fn representable_arguments_reach_facade_state_guards() {
    use lc_service::{
        ConfigureChat, ConfigureModels, MeetingContent, MeetingSettings, ModelInventory,
    };

    struct Guarded;

    impl ServiceFacade for Guarded {
        fn configure_models(&self, _: ConfigureModels) -> Result<ModelInventory> {
            Err(ServiceError::request_failed(
                "请先停止转写，再切换模型、推理设备或目录",
            ))
        }

        fn configure_chat(&self, request: ConfigureChat) -> Result<()> {
            MeetingSettings::default().with_chat(request).map(|_| ())
        }

        fn meeting_content(&self, _: &str) -> Result<MeetingContent> {
            Err(ServiceError::request_failed("请先打开会议"))
        }

        fn redact(&self, message: &str) -> String {
            message.into()
        }
    }

    let router = Router::new(&Guarded);
    for (method, params, message) in [
        (
            "models.configure",
            json!({"selected_model":"unknown","source":"absent"}),
            "请先停止转写，再切换模型、推理设备或目录",
        ),
        (
            "chat.configure",
            json!({"api_profile_id":"missing","model":"问".repeat(1025),"reasoning_effort":"bad"}),
            "请选择已有的聊天 API 配置",
        ),
        (
            "meetings.content",
            json!({"kind":"unknown"}),
            "请先打开会议",
        ),
    ] {
        assert_eq!(
            router
                .dispatch(method, params.as_object().unwrap())
                .unwrap_err()
                .message,
            message
        );
    }
}

#[test]
fn unused_values_do_not_prevent_starting_or_saving() {
    struct Binding;

    impl ServiceFacade for Binding {
        fn start(&self, request: StartSession) -> Result<StartedSession> {
            if request.mode == "captions" {
                assert!(request.title.is_empty());
                assert_eq!(request.selection.microphone_id.as_deref(), Some("\0"));
            }
            if request.mode == "file" {
                assert_eq!(request.selection.microphone_id, None);
                assert_eq!(request.selection.system_id, None);
                assert!(request.file.is_some());
            } else if let Some(system_id) = request.selection.system_id {
                assert!(system_id.contains('\0'));
            }
            Ok(StartedSession {
                session_id: "fixture".into(),
            })
        }

        fn set_api_profiles(&self, profiles: Vec<ApiProfile>, selected_id: &str) -> Result<()> {
            assert_eq!(profiles.len(), 3);
            assert_eq!(selected_id, "agy");
            assert_eq!(profiles[0].base_url, None);
            assert_eq!(profiles[0].protocol, None);
            assert_eq!(profiles[0].model, None);
            assert_eq!(profiles[1].base_url, None);
            assert_eq!(profiles[1].protocol.as_deref(), Some("chat_completions"));
            assert_eq!(profiles[1].api_key.as_deref(), Some(""));
            assert_eq!(profiles[2].api_key, None);
            assert_eq!(profiles[0].connection, "codex");
            assert_eq!(profiles[1].connection, "agy");
            Ok(())
        }

        fn configure_captions(&self, request: CaptionSettings) -> Result<()> {
            assert_eq!(request.api_profile_id, None);
            Ok(())
        }

        fn redact(&self, message: &str) -> String {
            message.into()
        }
    }

    let router = Router::new(&Binding);
    for (method, params) in [
        (
            "session.start",
            json!({"mode":"captions","title":null,"selection":{"source":"system","microphone_id":42}}),
        ),
        (
            "session.start",
            json!({"mode":"file","file":"fixture.wav","selection":{"source":"both","microphone_id":[],"system_id":{}}}),
        ),
        (
            "session.start",
            json!({"selection":{"source":"system","system_id":42}}),
        ),
        (
            "profiles.save",
            json!({"profiles":[{"id":"codex","name":"Codex","connection":"codex","base_url":null,"protocol":null,"model":null},{"id":"agy","name":"Agy","connection":"agy","base_url":null},{"id":"draft","name":"Draft","base_url":"http://localhost","model":null,"api_key":null,"executable":false}],"selected_id":"agy"}),
        ),
        (
            "captions.configure",
            json!({"enabled":false,"api_profile_id":42}),
        ),
        (
            "captions.configure",
            json!({"display_mode":"original","api_profile_id":{}}),
        ),
        ("captions.configure", json!({"api_profile_id":0})),
    ] {
        assert!(
            router.dispatch(method, params.as_object().unwrap()).is_ok(),
            "{method}"
        );
    }
}

#[test]
fn reserved_routes_keep_raw_arguments_and_facade_preflight_errors() {
    let router = Router::new(&Routes);
    assert_eq!(
        router.dispatch("summary.request", &Map::new()).unwrap(),
        false
    );
    assert_eq!(
        router.dispatch("chat.list", &Map::new()).unwrap(),
        json!({"meeting_id":null,"messages":[]})
    );
    assert_eq!(router.dispatch("chat.cancel", &Map::new()).unwrap(), false);
    for (method, params, code, message) in [
        (
            "chat.usage",
            json!({}),
            "not_implemented",
            "此接口将在第 3 步实现",
        ),
        ("chat.send", json!({}), "request_failed", "'question'"),
        (
            "chat.send",
            json!({"question":null}),
            "request_failed",
            "请先打开或开始会议",
        ),
        (
            "chat.compress",
            json!({"meeting_id":["旧会议"]}),
            "request_failed",
            "当前会议已切换，请重新打开上下文设置",
        ),
        (
            "chat.context.reset",
            json!({"meeting_id":null}),
            "request_failed",
            "当前会议已切换，请重新打开上下文设置",
        ),
        (
            "profiles.agent_catalog",
            json!({}),
            "request_failed",
            "'connection'",
        ),
        (
            "notes.from_chat",
            json!({"meeting_id":null,"request_id":["原值"]}),
            "not_implemented",
            "此接口将在第 3 步实现",
        ),
    ] {
        assert_eq!(
            router
                .dispatch(method, params.as_object().unwrap())
                .unwrap_err(),
            ServiceError::new(code, message),
            "{method}",
        );
    }
}
