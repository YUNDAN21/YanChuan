use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lc_meetings::agent_catalog::local_agent_catalog;
use lc_meetings::agent_process::{
    AgentCancellationScope, AgentProcess, AgentProcessRequest, AgentProcessSpawner,
};
use lc_meetings::chat::{ChatClient, ChatMessageInput};
use lc_meetings::client::{InferenceSettings, create_chat_client, create_summary_client};
use lc_meetings::http_transport::{HttpCancellationScope, HttpClient, HttpExchange, HttpRequest};
use lc_meetings::local_agent::{
    LocalAgentClient, LocalAgentSettings, find_executable, local_agent_version,
};
use lc_meetings::{Result, TranscriptEntry};
use parking_lot::Mutex;
use serde_json::{Value, json};

#[path = "support/golden.rs"]
mod golden;

const PRIVATE: &str = "private fixture diagnostics sk-test-fake-01";

#[derive(Default)]
struct Scope(AtomicBool);

impl AgentCancellationScope for Scope {
    fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn attach(&self, _: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
        Ok(())
    }

    fn detach(&self) {}
}

#[derive(Default)]
struct Script {
    lines: VecDeque<Vec<u8>>,
    stderr: Vec<u8>,
    code: i32,
}

impl Script {
    fn events(events: Vec<Value>) -> Self {
        Self {
            lines: events
                .into_iter()
                .map(|event| format!("{event}\n").into_bytes())
                .collect(),
            ..Self::default()
        }
    }

    fn from_golden(case: &Value) -> Self {
        Self {
            lines: strings(&case["response_lines"])
                .map(|line| line.into_bytes())
                .collect(),
            stderr: case["stderr"].as_str().unwrap().as_bytes().to_vec(),
            code: case["exit_code"].as_i64().unwrap() as i32,
        }
    }
}

#[derive(Default)]
struct Trace {
    executable: PathBuf,
    arguments: Vec<String>,
    timeout: Duration,
    frames: Vec<Vec<u8>>,
    read: usize,
    input_closed: bool,
    close: Option<bool>,
}

struct Pipe {
    label: String,
    script: Script,
    trace: Arc<Mutex<Trace>>,
}

impl AgentProcess for Pipe {
    fn directory(&self) -> &Path {
        Path::new(r"C:\fixture\agent-session")
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn stderr_tail(&self) -> Vec<u8> {
        self.script.stderr.clone()
    }

    fn send(&mut self, payload: &[u8]) -> Result<()> {
        self.trace.lock().frames.push(payload.to_vec());
        Ok(())
    }

    fn close_input(&mut self) -> Result<()> {
        self.trace.lock().input_closed = true;
        Ok(())
    }

    fn read_line(&mut self) -> Result<Option<Vec<u8>>> {
        self.trace.lock().read += 1;
        Ok(self.script.lines.pop_front())
    }

    fn wait(&mut self) -> Result<i32> {
        Ok(self.script.code)
    }

    fn close(&mut self, graceful: bool) {
        assert_eq!(self.trace.lock().close.replace(graceful), None);
    }
}

#[derive(Default)]
struct Spawner {
    scripts: Mutex<VecDeque<Script>>,
    traces: Mutex<Vec<Arc<Mutex<Trace>>>>,
}

impl Spawner {
    fn new(scripts: impl IntoIterator<Item = Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into_iter().collect()),
            ..Self::default()
        })
    }

    fn trace(&self, index: usize) -> Arc<Mutex<Trace>> {
        self.traces.lock()[index].clone()
    }
}

impl AgentProcessSpawner for Spawner {
    fn cancellation_scope(&self) -> Arc<dyn AgentCancellationScope> {
        Arc::new(Scope::default())
    }

    fn spawn(
        &self,
        request: &AgentProcessRequest,
        _: Arc<dyn AgentCancellationScope>,
    ) -> Result<Box<dyn AgentProcess>> {
        let trace = Arc::new(Mutex::new(Trace {
            executable: request.executable.clone(),
            arguments: request.arguments.clone(),
            timeout: request.timeout,
            ..Trace::default()
        }));
        self.traces.lock().push(trace.clone());
        Ok(Box::new(Pipe {
            label: request.label.clone(),
            script: self
                .scripts
                .lock()
                .pop_front()
                .expect("unexpected process spawn"),
            trace,
        }))
    }
}

struct NoHttp;

impl HttpClient for NoHttp {
    fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope> {
        panic!("local agent must not use HTTP");
    }

    fn prepare(&self, _: HttpRequest) -> Result<Box<dyn HttpExchange>> {
        panic!("local agent must not use HTTP");
    }
}

fn strings(value: &Value) -> impl Iterator<Item = String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
}

fn settings(agent: &str) -> LocalAgentSettings {
    LocalAgentSettings {
        agent: agent.into(),
        executable: std::env::current_exe().unwrap().to_str().unwrap().into(),
        model: String::new(),
        system_prompt: "使用中文。".into(),
        reasoning_effort: "default".into(),
        timeout: Duration::from_secs(90),
    }
}

fn golden_settings(case: &Value) -> LocalAgentSettings {
    let source = &case["settings"];
    let mut result = settings(source["agent"].as_str().unwrap());
    result.model = source["model"].as_str().unwrap().into();
    result.system_prompt = source["system_prompt"].as_str().unwrap().into();
    result.reasoning_effort = source["reasoning_effort"].as_str().unwrap().into();
    result.timeout = Duration::from_secs_f64(source["timeout_seconds"].as_f64().unwrap());
    result
}

fn frame_value(trace: &Trace, index: usize) -> Value {
    serde_json::from_slice(&trace.frames[index]).unwrap()
}

fn prompt(trace: &Trace, agent: &str) -> String {
    let last = frame_value(trace, trace.frames.len() - 1);
    let value = if agent == "agy" {
        &last["message"]["content"]
    } else {
        &last["params"]["input"][0]["text"]
    };
    value.as_str().unwrap().to_owned()
}

fn assert_safe(text: &str) {
    for private in [
        "周五交付",
        "合成结果",
        "private fixture",
        "sk-test-fake-01",
        "private input",
    ] {
        assert!(
            !text.contains(private),
            "a private fixture value reached diagnostics"
        );
    }
}

#[test]
fn agent_wire_matches_all_eight_python_golden_cases_byte_for_byte() {
    let fixture = golden::load("lc-meetings", "local_agent.json");
    for case in fixture["cases"].as_array().unwrap() {
        let settings = golden_settings(case);
        let id = case["id"].as_str().unwrap();
        let agent = settings.agent.clone();
        let spawner = Spawner::new([Script::from_golden(case)]);
        let client = LocalAgentClient::new(settings, spawner.clone()).unwrap();
        let messages =
            serde_json::from_value::<Vec<ChatMessageInput>>(case["messages"].clone()).unwrap();
        let mut deltas = Vec::new();
        let result = client.stream_chat(
            &messages,
            &AtomicBool::new(false),
            Some(&mut |delta| deltas.push(delta.to_owned())),
            "r1",
        );
        let trace = spawner.trace(0);
        let trace = trace.lock();

        assert_eq!(
            trace.arguments,
            strings(&case["argv"]).skip(1).collect::<Vec<_>>(),
            "{id}"
        );
        if let Some(expected) = case["settings_json"].as_str() {
            let settings = trace
                .arguments
                .windows(2)
                .find(|arg| arg[0] == "--settings")
                .unwrap();
            assert_eq!(settings[1].as_bytes(), expected.as_bytes(), "{id}");
        }
        assert_eq!(
            trace.frames,
            strings(&case["request_frames"])
                .map(|frame| {
                    // The Python fixture records the client version at capture time.
                    if agent == "codex" && frame.contains("\"method\": \"initialize\"") {
                        frame.replace(
                            "\"version\": \"0.3.0\"",
                            concat!("\"version\": \"", env!("CARGO_PKG_VERSION"), "\""),
                        )
                    } else {
                        frame
                    }
                    .into_bytes()
                })
                .collect::<Vec<_>>(),
            "{id}"
        );
        if trace.frames.len() > 1 || agent == "agy" {
            assert_eq!(
                prompt(&trace, &agent).as_bytes(),
                case["wrapped_prompt"].as_str().unwrap().as_bytes(),
                "{id}"
            );
        }
        assert_eq!(
            trace.input_closed,
            case["input_closed"].as_bool().unwrap(),
            "{id}"
        );
        assert_eq!(deltas, strings(&case["deltas"]).collect::<Vec<_>>(), "{id}");
        if let Some(expected) = case["outcome"]["answer"].as_str() {
            assert_eq!(result.unwrap().as_bytes(), expected.as_bytes(), "{id}");
            assert_eq!(trace.close, Some(true), "{id}");
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, "summary_error", "{id}");
            assert_eq!(
                error.message.as_bytes(),
                case["outcome"]["error"].as_str().unwrap().as_bytes(),
                "{id}"
            );
            assert_eq!(trace.close, Some(false), "{id}");
            assert_safe(&error.message);
        }
    }
}

#[test]
fn test_codex_catalog_paginates_and_reports_configured_model() {
    let pipe = Script::events(vec![
        json!({"id": 1, "result": {}}),
        json!({"id": 2, "result": {"config": {"model": "configured"}}}),
        json!({"id": 3, "result": {"data": [{"id": "recommended", "isDefault": true}], "nextCursor": "next"}}),
        json!({"id": 4, "result": {"data": [{"id": "configured", "displayName": "Configured model"}]}}),
    ]);
    let spawner = Spawner::new([pipe]);
    let settings = settings("codex");
    let catalog = local_agent_catalog(
        &settings,
        true,
        spawner.as_ref(),
        spawner.cancellation_scope(),
    )
    .unwrap();
    assert_eq!(
        catalog.executable,
        find_executable(&settings).unwrap().to_str().unwrap()
    );
    assert_eq!(catalog.default_model, "configured");
    assert_eq!(
        catalog
            .models
            .iter()
            .map(|model| (model.id.as_str(), model.label.as_str()))
            .collect::<Vec<_>>(),
        [
            ("recommended", "recommended"),
            ("configured", "Configured model")
        ]
    );
    assert!(catalog.warning.is_empty());
    let trace = spawner.trace(0);
    let trace = trace.lock();
    assert_eq!(trace.timeout, Duration::from_secs(15));
    let frames = (0..trace.frames.len())
        .map(|i| frame_value(&trace, i))
        .collect::<Vec<_>>();
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "initialize",
            "initialized",
            "config/read",
            "model/list",
            "model/list"
        ]
    );
    assert_eq!(frames[4]["params"]["cursor"], "next");
}

#[test]
fn test_agy_catalog_reads_current_selection_and_tab_separated_model_ids() {
    let default = || {
        Script::events(vec![json!({"status": "SUCCESS", "command": {
            "name": "model", "data": {"id": "my-current"}
        }})])
    };
    let muted = Script {
        lines: VecDeque::from([
            b"\xef\xbb\xbfmy-current\tCurrent model\r\n".to_vec(),
            b"another\tAnother model\n".to_vec(),
        ]),
        ..Script::default()
    };
    let spawner = Spawner::new([default(), default(), muted]);
    let settings = settings("agy");
    let catalog = local_agent_catalog(
        &settings,
        false,
        spawner.as_ref(),
        spawner.cancellation_scope(),
    )
    .unwrap();
    assert_eq!(catalog.default_model, "my-current");
    assert!(catalog.models.is_empty());
    assert_eq!(spawner.traces.lock().len(), 1);
    assert_eq!(
        spawner.trace(0).lock().arguments,
        ["--print", "/model", "--output-format", "json"]
    );
    assert_eq!(spawner.trace(0).lock().timeout, Duration::from_secs(18));

    let catalog = local_agent_catalog(
        &settings,
        true,
        spawner.as_ref(),
        spawner.cancellation_scope(),
    )
    .unwrap();
    assert_eq!(spawner.trace(2).lock().arguments, ["models"]);
    assert_eq!(
        catalog
            .models
            .iter()
            .map(|model| (model.id.as_str(), model.label.as_str()))
            .collect::<Vec<_>>(),
        [
            ("my-current", "Current model"),
            ("another", "Another model")
        ]
    );
}

#[test]
fn test_agent_client_streams_body_and_keeps_final_result() {
    let fixture = golden::load("lc-meetings", "local_agent.json");
    for agent in ["codex", "agy"] {
        let case = golden::case(&fixture, &format!("{agent}-default"));
        let mut settings = settings(agent);
        settings.model = " fixture-model ".into();
        let script = || {
            let mut script = Script::from_golden(case);
            script.stderr = PRIVATE.as_bytes().to_vec();
            script
        };
        let spawner = Spawner::new([script(), script()]);
        let summary = create_summary_client(
            InferenceSettings::LocalAgent(settings.clone()),
            Arc::new(NoHttp),
            spawner.clone(),
        )
        .unwrap();
        let entry = TranscriptEntry {
            id: 1,
            source_key: "001".into(),
            start_seconds: 30.,
            end_seconds: 34.,
            text: "周五交付。".into(),
        };
        assert_eq!(summary.model(), "fixture-model");
        assert_eq!(
            summary
                .summarize("合成会议", std::slice::from_ref(&entry), "上一段")
                .unwrap(),
            "周五交付🫨"
        );
        let sent = spawner.trace(0);
        let sent = sent.lock();
        assert_eq!(sent.executable, find_executable(&settings).unwrap());
        assert_eq!(sent.timeout, Duration::from_secs(90));
        assert!(sent.arguments.iter().all(|arg| !arg.contains("周五交付")));
        let wrapped = prompt(&sent, agent);
        let message: Value = serde_json::from_str(wrapped.lines().last().unwrap()).unwrap();
        let content: Value = serde_json::from_str(message[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(content["previous_context"], "上一段");
        assert_eq!(content["new_transcript"], json!([entry.markdown()]));
        drop(sent);

        let client = create_chat_client(
            InferenceSettings::LocalAgent(settings),
            Arc::new(NoHttp),
            spawner.clone(),
        )
        .unwrap();
        let messages = serde_json::from_value::<Vec<ChatMessageInput>>(json!([
            {"role": "assistant", "content": "上一问"}, {"role": "user", "content": "再问"}
        ]))
        .unwrap();
        let mut previews = Vec::new();
        let mut last_delta_read = 0;
        let answer = client
            .stream_chat(
                &messages,
                &AtomicBool::new(false),
                Some(&mut |text| {
                    last_delta_read = spawner.trace(1).lock().read;
                    previews.push(text.to_owned());
                }),
                "r1",
            )
            .unwrap();
        assert_eq!(answer, "周五交付🫨");
        assert_eq!(previews, ["周五", "交付🫨"]);
        let trace = spawner.trace(1);
        let trace = trace.lock();
        assert!(last_delta_read < trace.read);
        assert_eq!(
            serde_json::from_str::<Value>(prompt(&trace, agent).lines().last().unwrap()).unwrap(),
            json!(messages)
        );
        if agent == "codex" {
            let thread = frame_value(&trace, 3);
            assert_eq!(thread["params"]["ephemeral"], true);
            assert_eq!(thread["params"]["sandbox"], "read-only");
            assert_eq!(thread["params"]["approvalPolicy"], "never");
            assert_eq!(
                thread["params"]["config"]["mcp_servers"],
                json!({"fixture-only": {"enabled": false}})
            );
        } else {
            let json = trace
                .arguments
                .windows(2)
                .find(|args| args[0] == "--settings")
                .unwrap();
            let settings = serde_json::from_str::<Value>(&json[1]).unwrap();
            let denied = settings["permissions"]["deny"].as_array().unwrap();
            for tool in ["command(*)", "read_file(*)", "mcp(*)"] {
                assert!(denied.contains(&json!(tool)));
            }
        }
    }
}

#[test]
fn test_agent_failure_returns_safe_message() {
    let spawner = Spawner::new([Script {
        stderr: format!("{PRIVATE}: not logged in").into_bytes(),
        code: 1,
        ..Script::default()
    }]);
    let client = LocalAgentClient::new(settings("agy"), spawner).unwrap();
    let failure = client.generate("private input").unwrap_err();
    assert_eq!(
        failure.message,
        "请先在 Antigravity (agy) 命令行中登录，再重试"
    );
    assert_safe(&failure.message);
}

#[test]
fn agent_summary_uses_python_content_at_all_previous_context_boundaries() {
    let source = golden::load("lc-meetings", "summary_prompts.json");
    for case in source["cases"].as_array().unwrap() {
        let script = Script::events(vec![json!({"event": "result", "result": {
            "status": "SUCCESS", "response": "summary"
        }})]);
        let spawner = Spawner::new([script]);
        let mut settings = settings("agy");
        settings.system_prompt = case["system_prompt"].as_str().unwrap().to_owned();
        let client = create_summary_client(
            InferenceSettings::LocalAgent(settings),
            Arc::new(NoHttp),
            spawner.clone(),
        )
        .unwrap();
        let entries =
            serde_json::from_value::<Vec<TranscriptEntry>>(case["entries"].clone()).unwrap();
        client
            .summarize(
                case["title"].as_str().unwrap(),
                &entries,
                case["previous_summary"].as_str().unwrap(),
            )
            .unwrap();
        let wrapping = prompt(&spawner.trace(0).lock(), "agy");
        let message = serde_json::from_str::<Value>(wrapping.lines().last().unwrap()).unwrap();
        assert_eq!(
            message[0]["content"].as_str().unwrap().as_bytes(),
            case["content"].as_str().unwrap().as_bytes()
        );
    }
}

#[test]
fn catalog_keeps_partial_models_and_rejects_looped_cursor() {
    let pipe = Script::events(vec![
        json!({"id": 1, "result": {}}),
        json!({"id": 2, "result": {"config": {"model": "bad\tmodel"}}}),
        json!({"id": 3, "result": {"data": [
            {"model": "hidden", "hidden": true, "isDefault": true},
            {"model": "默认🫨", "isDefault": true, "displayName": "new\nline"},
            {"id": "other"}
        ], "nextCursor": "loop"}}),
        json!({"id": 4, "result": {"data": [
            {"id": "other", "displayName": "Other model"},
            {"model": "\u{feff}", "id": "fallback"}
        ], "nextCursor": "loop"}}),
    ]);
    let spawner = Spawner::new([pipe]);
    let catalog = local_agent_catalog(
        &settings("codex"),
        true,
        spawner.as_ref(),
        spawner.cancellation_scope(),
    )
    .unwrap();
    assert_eq!(catalog.default_model, "默认🫨");
    assert_eq!(
        catalog
            .models
            .iter()
            .map(|model| (model.id.as_str(), model.label.as_str()))
            .collect::<Vec<_>>(),
        [
            ("默认🫨", "默认🫨"),
            ("other", "Other model"),
            ("fallback", "fallback")
        ]
    );
    assert_eq!(catalog.warning, "Codex 返回的模型分页信息无效");
    assert_eq!(spawner.trace(0).lock().close, Some(false));
}

#[test]
fn agy_catalog_preserves_warnings_and_applies_lossy_utf8() {
    let spawner = Spawner::new([
        Script {
            lines: VecDeque::from([b"not-json\n".to_vec()]),
            ..Script::default()
        },
        Script {
            lines: VecDeque::from([
                b"\xef\xbb\xbfa\tTitle \xff\nbad id\tSkipped\n".to_vec(),
                b"b\tOther\na\tNew \xff".to_vec(),
            ]),
            ..Script::default()
        },
    ]);
    let catalog = local_agent_catalog(
        &settings("agy"),
        true,
        spawner.as_ref(),
        spawner.cancellation_scope(),
    )
    .unwrap();
    assert!(catalog.default_model.is_empty());
    assert_eq!(
        catalog
            .models
            .iter()
            .map(|model| (model.id.as_str(), model.label.as_str()))
            .collect::<Vec<_>>(),
        [("a", "New �"), ("b", "Other")]
    );
    assert_eq!(catalog.warning, "agy 未返回当前模型");

    let denied = || Script {
        stderr: b"not logged in".to_vec(),
        code: 1,
        ..Script::default()
    };
    let spawner = Spawner::new([denied(), denied()]);
    let catalog = local_agent_catalog(
        &settings("agy"),
        true,
        spawner.as_ref(),
        spawner.cancellation_scope(),
    )
    .unwrap();
    assert_eq!(
        catalog.warning,
        "请先在 Antigravity (agy) 命令行中登录，再重试"
    );
}

#[test]
fn codex_rejects_server_requests_without_replying() {
    let script = Script::events(vec![
        json!({"id": 99, "method": "item/commandExecution/requestApproval"}),
    ]);
    let spawner = Spawner::new([script]);
    let client = LocalAgentClient::new(settings("codex"), spawner.clone()).unwrap();
    assert_eq!(
        client.generate("question").unwrap_err().message,
        "Codex 未返回有效结果，请检查命令行登录与模型配置后重试"
    );
    let trace = spawner.trace(0);
    let trace = trace.lock();
    assert_eq!(trace.frames.len(), 1);
    assert_eq!(frame_value(&trace, 0)["method"], "initialize");
    assert_eq!(trace.close, Some(false));
}

#[test]
fn invalid_settings_and_pre_cancelled_operations_do_not_spawn() {
    let mut invalid = settings("agy");
    invalid.reasoning_effort = "none".into();
    assert_eq!(
        invalid.validate().unwrap_err().message,
        "Antigravity (agy) 不支持所选思考强度"
    );
    invalid.reasoning_effort = "high".into();
    invalid.model = " -option".into();
    assert_eq!(
        invalid.validate().unwrap_err().message,
        "本地 Agent 路径或模型无效"
    );
    invalid.model.clear();
    invalid.system_prompt = "\u{1c} ".into();
    assert_eq!(
        invalid.validate().unwrap_err().message,
        "本地 Agent 需要有效的提示词和超时时间"
    );

    let spawner = Spawner::new([]);
    let settings = settings("codex");
    let scope = spawner.cancellation_scope();
    scope.cancel();
    assert_eq!(
        local_agent_catalog(&settings, true, spawner.as_ref(), scope.clone())
            .unwrap_err()
            .code,
        "cancelled"
    );
    assert_eq!(
        local_agent_version(&settings, spawner.as_ref(), scope)
            .unwrap_err()
            .code,
        "cancelled"
    );
    let client = LocalAgentClient::new(settings, spawner.clone()).unwrap();
    assert_eq!(
        client
            .stream_chat(&[], &AtomicBool::new(true), None, "")
            .unwrap_err()
            .code,
        "cancelled"
    );
    assert!(spawner.traces.lock().is_empty());
}

#[test]
fn captured_agent_diagnostics_only_include_safe_metadata() {
    const CHILD: &str = "LC_F2_DIAGNOSTIC_CHILD";
    if std::env::var_os(CHILD).is_some() {
        test_agent_client_streams_body_and_keeps_final_result();
        test_agent_failure_returns_safe_message();
        return;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .args([
            "--exact",
            "captured_agent_diagnostics_only_include_safe_metadata",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_safe(&stdout);
    assert_safe(&stderr);
    assert!(output.status.success(), "isolated diagnostics test failed");
    for provider in ["codex", "agy"] {
        assert!(stderr.contains(&format!("provider={provider} request=r1 result=completed")));
    }
    assert!(stderr.contains("first_text="));
    assert!(stderr.contains("deltas=2"));
}

#[test]
fn version_rejects_nonzero_exit_and_missing_semver() {
    for script in [
        Script {
            code: 1,
            lines: [b"agent 1.2.3\n".to_vec()].into(),
            ..Default::default()
        },
        Script {
            lines: [b"agent unknown\n".to_vec()].into(),
            ..Default::default()
        },
    ] {
        let spawner = Spawner::new([script]);
        let error = local_agent_version(
            &settings("codex"),
            spawner.as_ref(),
            spawner.cancellation_scope(),
        )
        .unwrap_err();
        assert_eq!(error.message, "无法读取 Codex 版本，请检查所选命令行程序");
        assert_eq!(error.code, "summary_error");
        assert!(spawner.trace(0).lock().input_closed);
    }
}

#[test]
fn summary_cancellable_returns_result_and_honors_pre_cancel() {
    let fixture = golden::load("lc-meetings", "local_agent.json");
    for agent in ["codex", "agy"] {
        let case = golden::case(&fixture, &format!("{agent}-default"));
        let spawner = Spawner::new([Script::from_golden(case)]);
        let client = create_summary_client(
            InferenceSettings::LocalAgent(settings(agent)),
            Arc::new(NoHttp),
            spawner.clone(),
        )
        .unwrap();
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            client
                .summarize_cancellable("会议", &[], "", &cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert!(spawner.traces.lock().is_empty());
        cancelled.store(false, Ordering::Release);
        assert_eq!(
            client
                .summarize_cancellable("会议", &[], "", &cancelled)
                .unwrap(),
            "周五交付🫨"
        );
        assert_eq!(spawner.traces.lock().len(), 1);
    }
}
