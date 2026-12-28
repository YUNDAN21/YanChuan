use lc_backend::Router;
use lc_meetings::{ApiProfile, PromptTemplate};
use lc_service::{
    CaptionSettings, Result, ServiceError, ServiceFacade, StartSession, StartedSession,
    SubtitleSplit,
};
use serde_json::{Map, Value, json};

#[test]
fn recording_quality_preserves_per_track_rate_and_rejects_out_of_range_values() {
    struct RecordingRoutes;
    impl ServiceFacade for RecordingRoutes {
        fn redact(&self, text: &str) -> String {
            text.to_owned()
        }
        fn configure_recording_quality(
            &self,
            _: &str,
            _: i64,
            _: Option<&str>,
            kbps: Option<u32>,
        ) -> Result<lc_service::Configuration> {
            let settings = lc_service::MeetingSettings {
                recording_kbps: kbps.unwrap_or_default(),
                ..Default::default()
            };
            Ok(settings.configuration(&Default::default(), &Default::default(), Default::default()))
        }
    }
    let router = Router::new(&RecordingRoutes);
    let configure = |kbps: u64| {
        let params = json!({"mode":"all","kbps":kbps});
        router.dispatch("recordings.configure", params.as_object().unwrap())
    };
    let saved = configure(64).unwrap();
    assert_eq!(saved["recording_kbps"], 64);
    assert_eq!(saved["recording_bytes_per_hour"], 57_600_000);
    for kbps in [65, 4_294_967_360] {
        assert_eq!(
            configure(kbps).unwrap_err(),
            ServiceError::request_failed("请选择录音音质。")
        );
    }
}

#[test]
fn speaker_routes_preserve_request_and_operation() {
    struct VoiceRoutes;
    impl ServiceFacade for VoiceRoutes {
        fn redact(&self,text:&str)->String { text.to_owned() }
        fn voice_action(&self, method: &str, params: &Map<String, Value>) -> Result<Value> {
            Ok(json!([method, params]))
        }
    }
    let router = Router::new(&VoiceRoutes);
    let args = json!({"meeting_id":"meeting-a","generation":17,"revision":2});
    for method in [
        "speakers.correct",
        "speakers.analyze",
        "speakers.cancel",
        "voiceprints.list",
        "voiceprints.clip",
        "voiceprints.configure",
        "voiceprints.download",
        "voiceprints.recordings",
        "voiceprints.excerpts",
        "voiceprints.recommendations",
        "voiceprints.preview",
        "voiceprints.release",
        "voiceprints.add",
        "voiceprints.enroll",
        "voiceprints.undo",
        "voiceprints.rename",
        "voiceprints.forget",
    ] {
        assert_eq!(
            router.dispatch(method, args.as_object().unwrap()).unwrap(),
            json!([method, args])
        );
    }
}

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

#[test]
fn vocabulary_wire_format_keeps_single_words_and_explicit_pairs_separate() {
    use lc_meetings::store::TextCorrection;
    use lc_service::lexicon::Lexicon;

    #[derive(Default)]
    struct Local(std::sync::Mutex<Lexicon>);
    impl ServiceFacade for Local {
        fn redact(&self, message: &str) -> String {
            message.into()
        }
        fn save_lexicon(&self, value: Lexicon) -> Result<()> {
            *self.0.lock().unwrap() = value;
            Ok(())
        }
        fn lexicon(&self) -> Result<Lexicon> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn corrections(&self, id: Option<&str>) -> Result<Vec<TextCorrection>> {
            let Some(id) = id else {
                return Ok(vec![]);
            };
            assert_eq!(id, "fixture");
            Ok(vec![TextCorrection {
                unprompted: None, suggestion: None,
                start_seconds: 0.5,
                original: "延川字幕".into(),
                text: "言川字幕".into(),
            }])
        }
    }
    let service = Local::default();
    let router = Router::new(&service);
    let call = |method: &str, params: Value| router.dispatch(method, params.as_object().unwrap());
    let mut lexicon = json!({"enabled":true, "hints":true,
        "entries":[{"standard":"灵枢"},{"alias":"延川字幕","standard":"言川字幕"}]});
    for guarded in [false, true] {
        if guarded {
            lexicon["guarded"] = Value::Bool(true);
        }
        assert_eq!(
            call("lexicon.save", json!({"lexicon":lexicon})).unwrap(),
            true
        );
        let mut expected = lexicon.clone();
        expected["entries"][0]["alias"] = json!("");
        assert_eq!(call("lexicon.get", json!({})).unwrap(), expected);
        for invalid in [
            json!({"standard":"示例保密词","extra":true}),
            json!({"standard":["示例保密词"]}),
        ] {
            let bad = json!({"lexicon":{"enabled":true,"hints":true,"entries":[invalid]}});
            let error = call("lexicon.save", bad).unwrap_err();
            assert_eq!(error.message, "词库格式无效。");
            assert_eq!(call("lexicon.get", json!({})).unwrap(), expected);
        }
    }
    assert_eq!(call("lexicon.review", json!({})).unwrap(), json!([]));
    assert_eq!(
        call("lexicon.review", json!({"meeting_id":"fixture"})).unwrap(),
        json!([{"start_seconds":0.5,"original":"延川字幕","text":"言川字幕"}])
    );
    assert!(call("lexicon.review", json!({"meeting_id":false})).is_err());
}

#[test]
fn omitted_anonymous_and_named_speaker_settings_round_trip() {
    use lc_meetings::store::{SpeakerEdit, Speakers};
    struct Local;
    impl ServiceFacade for Local {
        fn redact(&self, message: &str) -> String {
            message.into()
        }
        fn start(&self, request: StartSession) -> Result<StartedSession> {
            Ok(StartedSession {
                session_id: request
                    .participants
                    .map(|names| names.join(","))
                    .unwrap_or_else(|| "off".into()),
            })
        }
        fn update_speakers(&self, meeting_id: &str, settings: SpeakerEdit) -> Result<Speakers> {
            assert_eq!(meeting_id, "fixture");
            assert_eq!(settings.bindings.get(&33).unwrap(), "测试乙");
            assert_eq!(settings.overrides.get(&4), Some(&33));
            Ok(Speakers {
                undo_group_entry: None,
                continuations: Default::default(),
                settings,
                turns: [(4, 1)].into(),
                labels: Default::default(),
                sources: Default::default(),
            })
        }
    }
    let router = Router::new(&Local);
    for (params, expected) in [
        (json!({}), "off"),
        (json!({"participants":[]}), ""),
        (json!({"participants":["测试甲","测试乙"]}), "测试甲,测试乙"),
    ] {
        let result = router
            .dispatch("session.start", params.as_object().unwrap())
            .unwrap();
        assert_eq!(result["session_id"], expected);
    }
    let settings = json!({"revision":2,"participants":["测试甲","测试乙"],"bindings":{"33":"测试乙"},"overrides":{"4":33}});
    let params = json!({"meeting_id":"fixture","settings":settings});
    assert_eq!(
        router
            .dispatch("speakers.update", params.as_object().unwrap())
            .unwrap(),
        json!({"settings":settings,"turns":{"4":1}})
    );
    for (method, params) in [
        ("session.start", json!({"participants":"示例姓名"})),
        (
            "speakers.update",
            json!({"meeting_id":"fixture","settings":{"revision":"示例姓名"}}),
        ),
    ] {
        let error = router
            .dispatch(method, params.as_object().unwrap())
            .unwrap_err();
        assert!(!error.message.contains("示例姓名"));
    }
}

#[test]
fn subject_settings_roundtrip_is_explicit_and_errors_do_not_echo_contents() {
    use lc_service::lexicon::LexiconBook;
    struct Books(std::sync::Mutex<LexiconBook>);
    impl ServiceFacade for Books {
        fn redact(&self, s: &str) -> String {
            s.into()
        }
        fn lexicon_book(&self) -> Result<LexiconBook> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save_lexicon_book(&self, mut book: LexiconBook) -> Result<LexiconBook> {
            book.revision += 1;
            *self.0.lock().unwrap() = book.clone();
            Ok(book)
        }
    }
    let mut book = json!({"revision":0,"universal":{"enabled":true,"hints":true,"entries":[]},"groups":[],"active_group":null});
    let books = Books(std::sync::Mutex::new(
        serde_json::from_value(book.clone()).unwrap(),
    ));
    let router = Router::new(&books);
    let call = |op: &str, params: Value| router.dispatch(op, params.as_object().unwrap());
    assert_eq!(call("lexicon.book", json!({})).unwrap(), book);
    book["groups"] = json!([{"name":"模拟专题","entries":[{"standard":"目标词","alias":""}]}]);
    book["active_group"] = json!("模拟专题");
    let saved = call("lexicon.saveBook", json!({"book":book})).unwrap();
    book["revision"] = json!(1);
    assert_eq!(saved, book);
    book["groups"][0]["sensitive"] = json!("模拟私有词");
    let err = call("lexicon.saveBook", json!({"book":book})).unwrap_err();
    assert!(!err.message.contains("模拟"));
    assert_eq!(call("lexicon.book", json!({})).unwrap(), saved);
}

#[test]
fn manual_transcript_calls_are_strict_and_do_not_echo_bad_inputs() {
    use lc_meetings::store::{EditAction, EditedText, TextEdit, TextReview};
    struct Handler;
    impl ServiceFacade for Handler {
        fn redact(&self, message: &str) -> String {
            message.into()
        }
        fn review_text(&self, id: &str, entry_id: i64) -> Result<TextReview> {
            assert_eq!((id, entry_id), ("current", 2));
            Ok(TextReview {
                unprompted: None, suggestion: None,
                entry_id,
                automatic: "自动".into(),
                original: "原文".into(),
                current: "当前".into(),
                state: Default::default(),
            })
        }
        fn edit_text(&self, id: &str, edit: TextEdit) -> Result<EditedText> {
            assert_eq!(id, "current");
            assert_eq!(edit.entry_id, 2);
            let text = match edit.action {
                EditAction::Replace { replacement, .. } => replacement,
                EditAction::Undo {} => "自动".into(),
            };
            Ok(EditedText {
                entry: lc_meetings::TranscriptEntry {
                    id: 2,
                    source_key: "file:2".into(),
                    start_seconds: 0.,
                    end_seconds: 1.,
                    text,
                },
                state: Default::default(),
            })
        }
    }
    let router = Router::new(&Handler);
    let call = |op: &str, params: Value| router.dispatch(op, params.as_object().unwrap());
    assert_eq!(
        call(
            "transcript.review",
            json!({"meeting_id":"current","entry_id":2})
        )
        .unwrap()["automatic"],
        "自动"
    );
    for value in [json!(false), json!(-1), json!(2.5), json!("2")] {
        assert!(
            call(
                "transcript.review",
                json!({"meeting_id":"current","entry_id":value})
            )
            .is_err()
        );
    }
    let apply = |action: Value| {
        call(
            "transcript.edit",
            json!({"meeting_id":"current","edit":{"entry_id":2,"revision":0,"action":action}}),
        )
    };
    assert_eq!(apply(json!({"kind":"replace","start_utf16":0,"end_utf16":1,"expected":"错","replacement":"正"})).unwrap()["entry"]["text"],"正");
    assert_eq!(
        apply(json!({"kind":"undo"})).unwrap()["entry"]["text"],
        "自动"
    );
    for bad in [
        json!({"kind":"undo","extra":"保密测试"}),
        json!({"kind":"replace","expected":"保密测试"}),
    ] {
        let err = apply(bad).unwrap_err();
        assert!(!err.message.contains("保密"));
    }
}

#[test]
fn cancel_download_requires_the_original_target_and_generation() {
    struct Downloads;
    impl ServiceFacade for Downloads {
        fn redact(&self, text: &str) -> String {
            text.to_owned()
        }
        fn cancel_download(&self, target: &str, generation: u64) -> Result<()> {
            assert_eq!((target, generation), ("speakers", 17));
            Ok(())
        }
    }
    let router = Router::new(&Downloads);
    for invalid in [
        json!({}),
        json!({"target":"speakers"}),
        json!({"generation":17}),
        json!({"target":null,"generation":null}),
        json!({"target":"speakers","generation":-1}),
    ] {
        assert!(
            router
                .dispatch("models.cancel", invalid.as_object().unwrap())
                .is_err()
        );
    }
    assert!(
        router
            .dispatch(
                "models.cancel",
                json!({"target":"speakers","generation":17})
                    .as_object()
                    .unwrap()
            )
            .is_ok()
    );
}
