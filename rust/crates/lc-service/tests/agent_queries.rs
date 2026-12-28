#![cfg(windows)]

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::Result;
use lc_meetings::agent_process::{
    AgentCancellationScope, AgentProcess, AgentProcessRequest, AgentProcessSpawner,
    WindowsAgentProcessSpawner,
};
use lc_meetings::local_agent::LocalAgentSettings;
use lc_meetings::path::path_to_string;
use lc_pycompat::{JsonOptions, json_dumps};
use lc_service::agent_queries::{ApiQueryCancellations, agent_catalog, agent_version};
use parking_lot::Mutex;
use serde_json::json;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

#[path = "../../lc-meetings/tests/support/golden.rs"]
mod golden;
#[path = "../../lc-meetings/tests/support/fake_agent.rs"]
mod locator;

fn settings(agent: &str) -> LocalAgentSettings {
    static ERROR_MODE: Once = Once::new();
    ERROR_MODE.call_once(|| {
        // SAFETY: This process sets its own inherited error mode before starting a fixture.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        }
    });
    LocalAgentSettings {
        agent: agent.into(),
        executable: locator::fake_agent().to_str().unwrap().into(),
        model: String::new(),
        system_prompt: "测试查询".into(),
        reasoning_effort: "default".into(),
        timeout: Duration::from_secs(90),
    }
}

#[derive(Default)]
struct Trace {
    launches: Mutex<Vec<(Vec<String>, Duration)>>,
    frames: Mutex<Vec<Vec<u8>>>,
    directory: Mutex<PathBuf>,
}

#[derive(Default)]
struct Spawner {
    trace: Arc<Trace>,
    fixture_args: Option<Vec<String>>,
    timeout: Option<Duration>,
    tree_ready: Option<mpsc::Sender<Vec<OwnedHandle>>>,
}

impl AgentProcessSpawner for Spawner {
    fn cancellation_scope(&self) -> Arc<dyn AgentCancellationScope> {
        WindowsAgentProcessSpawner.cancellation_scope()
    }

    fn spawn(
        &self,
        request: &AgentProcessRequest,
        cancellation: Arc<dyn AgentCancellationScope>,
    ) -> Result<Box<dyn AgentProcess>> {
        self.trace
            .launches
            .lock()
            .push((request.arguments.clone(), request.timeout));
        let request = AgentProcessRequest {
            executable: request.executable.clone(),
            arguments: self
                .fixture_args
                .clone()
                .unwrap_or_else(|| request.arguments.clone()),
            label: request.label.clone(),
            timeout: self.timeout.unwrap_or(request.timeout),
        };
        let mut process = WindowsAgentProcessSpawner.spawn(&request, cancellation)?;
        *self.trace.directory.lock() = process.directory().to_owned();
        if let Some(ready) = &self.tree_ready {
            let tree = (0..3)
                .map(|_| {
                    let line = process.read_line()?.expect("fixture PID");
                    let line = std::str::from_utf8(&line).unwrap();
                    let pid = line.trim().strip_prefix("pid ").unwrap().parse().unwrap();
                    // SAFETY: The fixture reports its own process IDs. Handles are non-inheritable.
                    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                    assert!(!raw.is_null());
                    // SAFETY: OpenProcess returned a new handle owned by this test.
                    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
                })
                .collect::<Result<Vec<_>>>()?;
            ready.send(tree).unwrap();
        }
        Ok(Box::new(TracedProcess {
            process,
            trace: self.trace.clone(),
        }))
    }
}

struct TracedProcess {
    process: Box<dyn AgentProcess>,
    trace: Arc<Trace>,
}

impl AgentProcess for TracedProcess {
    fn directory(&self) -> &Path {
        self.process.directory()
    }

    fn label(&self) -> &str {
        self.process.label()
    }

    fn stderr_tail(&self) -> Vec<u8> {
        self.process.stderr_tail()
    }

    fn send(&mut self, payload: &[u8]) -> Result<()> {
        self.trace.frames.lock().push(payload.to_vec());
        self.process.send(payload)
    }

    fn close_input(&mut self) -> Result<()> {
        self.process.close_input()
    }

    fn read_line(&mut self) -> Result<Option<Vec<u8>>> {
        self.process.read_line()
    }

    fn wait(&mut self) -> Result<i32> {
        self.process.wait()
    }

    fn close(&mut self, graceful: bool) {
        self.process.close(graceful);
    }
}

#[test]
fn agent_version_and_catalog_use_fake_executable_and_expected_query_wire() {
    let registry = ApiQueryCancellations::default();
    let spawner = Arc::new(Spawner::default());
    let codex = settings("codex");
    assert_eq!(
        agent_version(&codex, spawner.clone(), &registry).unwrap(),
        "0.1.0"
    );
    let catalog = agent_catalog(&codex, true, spawner.clone(), &registry).unwrap();
    assert_eq!(
        catalog.executable,
        path_to_string(
            &Path::new(&codex.executable)
                .components()
                .collect::<PathBuf>()
        )
        .unwrap()
    );
    assert_eq!(catalog.default_model, "configured");
    assert_eq!(
        json!(catalog.models),
        json!([
            {"id": "recommended", "label": "recommended"},
            {"id": "configured", "label": "Configured model"},
        ])
    );
    assert_eq!(catalog.warning, "");

    let fixture = golden::load("lc-meetings", "local_agent.json");
    let case = golden::case(&fixture, "codex-default");
    {
        let launches = spawner.trace.launches.lock();
        assert_eq!(
            launches[0],
            (vec!["--version".into()], Duration::from_secs(10))
        );
        assert_eq!(
            json!(launches[1].0),
            json!(&case["argv"].as_array().unwrap()[1..])
        );
        assert_eq!(launches[1].1, Duration::from_secs(15));
    }
    {
        let frames = spawner.trace.frames.lock();
        let expected = case["request_frames"].as_array().unwrap();
        let cwd = spawner.trace.directory.lock();
        let path = |path| {
            json_dumps(
                &json!(path),
                JsonOptions {
                    ensure_ascii: false,
                    ..JsonOptions::default()
                },
            )
            .unwrap()
        };
        let fixture_cwd = path(r"C:\fixture\agent-session");
        let actual_cwd = path(path_to_string(&cwd).unwrap().as_ref());
        for (actual, expected) in frames.iter().zip(&expected[..3]) {
            let expected = golden::current_client_frame(expected.as_str().unwrap())
                .replace(&fixture_cwd, &actual_cwd);
            assert_eq!(actual, expected.as_bytes());
        }
        assert_eq!(frames.len(), 5);
        let last: serde_json::Value = serde_json::from_slice(&frames[4]).unwrap();
        assert_eq!(last["method"], "model/list");
        assert_eq!(last["params"]["cursor"], "next");
    }

    spawner.trace.frames.lock().clear();
    let default_only = agent_catalog(&codex, false, spawner.clone(), &registry).unwrap();
    assert_eq!(default_only.default_model, "configured");
    assert!(default_only.models.is_empty());
    assert_eq!(spawner.trace.frames.lock().len(), 3);

    let agy = settings("agy");
    let catalog = agent_catalog(&agy, true, spawner.clone(), &registry).unwrap();
    assert_eq!(catalog.default_model, "my-current");
    assert_eq!(
        json!(catalog.models),
        json!([
            {"id": "my-current", "label": "Current model"},
            {"id": "another", "label": "Another model"},
        ])
    );
    let catalog = agent_catalog(&agy, false, spawner.clone(), &registry).unwrap();
    assert_eq!(catalog.default_model, "my-current");
    assert!(catalog.models.is_empty());
    let launches = spawner.trace.launches.lock();
    for (launch, args) in launches[3..].iter().zip([
        &["--print", "/model", "--output-format", "json"][..],
        &["models"][..],
        &["--print", "/model", "--output-format", "json"][..],
    ]) {
        assert_eq!(launch.0, args);
        assert_eq!(launch.1, Duration::from_secs(18));
    }
    assert_eq!(launches.len(), 6);
    assert!(!spawner.trace.directory.lock().exists());
}

#[test]
fn bad_path_and_agent_stderr_project_safe_errors_and_warnings() {
    let registry = ApiQueryCancellations::default();
    let spawner = Arc::new(Spawner {
        fixture_args: Some(vec!["--fixture-nonzero".into()]),
        ..Spawner::default()
    });
    let mut codex = settings("codex");
    let valid = std::mem::replace(&mut codex.executable, "relative.exe".into());
    let error = agent_version(&codex, spawner.clone(), &registry).unwrap_err();
    assert_eq!(error.code, "request_failed");
    assert_eq!(error.message, "请选择有效的 codex.exe 完整路径");
    assert!(spawner.trace.launches.lock().is_empty());
    codex.executable = valid;
    let error = agent_version(&codex, spawner.clone(), &registry).unwrap_err();
    assert_eq!(error.code, "request_failed");
    assert_eq!(error.message, "无法读取 Codex 版本，请检查所选命令行程序");

    let agy = settings("agy");
    let catalog = agent_catalog(&agy, true, spawner, &registry).unwrap();
    assert_eq!(
        catalog.warning,
        "请先在 Antigravity (agy) 命令行中登录，再重试"
    );
    assert!(!catalog.warning.contains("sk-test-fake-01"));
}

#[test]
fn agy_version_uses_the_same_safe_version_error_on_failure() {
    let registry = ApiQueryCancellations::default();
    let agy = settings("agy");
    let normal = Arc::new(Spawner::default());
    assert_eq!(
        agent_version(&agy, normal.clone(), &registry).unwrap(),
        "0.1.0"
    );
    assert_eq!(
        normal.trace.launches.lock().as_slice(),
        &[(vec!["--version".into()], Duration::from_secs(10))]
    );

    let failing = Arc::new(Spawner {
        fixture_args: Some(vec!["--fixture-nonzero".into()]),
        ..Spawner::default()
    });
    let error = agent_version(&agy, failing.clone(), &registry).unwrap_err();
    assert_eq!(error.code, "request_failed");
    assert_eq!(
        error.message,
        "无法读取 Antigravity (agy) 版本，请检查所选命令行程序"
    );
    assert!(!failing.trace.directory.lock().exists());
}

#[test]
fn codex_catalog_preserves_partial_results_with_safe_warning() {
    let registry = ApiQueryCancellations::default();
    let codex = settings("codex");
    let spawner = Arc::new(Spawner {
        fixture_args: Some(vec!["--fixture-codex-catalog-failure".into()]),
        ..Spawner::default()
    });
    let catalog = agent_catalog(&codex, true, spawner.clone(), &registry).unwrap();
    assert_eq!(
        catalog.executable,
        path_to_string(
            &Path::new(&codex.executable)
                .components()
                .collect::<PathBuf>()
        )
        .unwrap()
    );
    assert_eq!(catalog.default_model, "configured");
    assert_eq!(
        json!(catalog.models),
        json!([{"id":"recommended","label":"recommended"}])
    );
    assert_eq!(catalog.warning, "请先在 Codex 命令行中登录，再重试");
    assert_eq!(spawner.trace.frames.lock().len(), 5);
    assert!(!spawner.trace.directory.lock().exists());
}

#[test]
fn version_timeout_reaps_the_whole_tree() {
    let (ready, tree) = mpsc::channel();
    let spawner = Arc::new(Spawner {
        fixture_args: Some(vec!["--fixture-tree".into()]),
        timeout: Some(Duration::from_secs(1)),
        tree_ready: Some(ready),
        ..Spawner::default()
    });
    let registry = ApiQueryCancellations::default();
    let started = Instant::now();
    let error = agent_version(&settings("codex"), spawner.clone(), &registry).unwrap_err();
    assert_eq!(error.code, "request_failed");
    assert_eq!(error.message, "Codex 等待超时，请重试");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(spawner.trace.launches.lock()[0].1, Duration::from_secs(10));
    assert_tree_ended(tree.recv_timeout(Duration::from_secs(1)).unwrap());
    assert!(!spawner.trace.directory.lock().exists());
}

#[test]
fn shutdown_cancels_inflight_catalog_and_reaps_the_whole_tree() {
    let (ready, tree) = mpsc::channel();
    let spawner = Arc::new(Spawner {
        fixture_args: Some(vec!["--fixture-tree".into()]),
        tree_ready: Some(ready),
        ..Spawner::default()
    });
    let registry = Arc::new(ApiQueryCancellations::default());
    let codex = settings("codex");
    let query = {
        let (registry, spawner) = (registry.clone(), spawner.clone());
        thread::spawn(move || {
            catch_unwind(AssertUnwindSafe(|| {
                agent_catalog(&codex, true, spawner, &registry)
            }))
        })
    };
    let tree = tree.recv_timeout(Duration::from_secs(5)).unwrap();
    let started = Instant::now();
    registry.cancel_all();
    let error = query.join().unwrap().unwrap().unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert_eq!(error.message, "已取消本地 Agent 查询。");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_tree_ended(tree);
    assert!(!spawner.trace.directory.lock().exists());

    let queued = agent_version(&settings("agy"), spawner.clone(), &registry).unwrap_err();
    assert_eq!(queued, error);
    assert_eq!(spawner.trace.launches.lock().len(), 1);
}

fn assert_tree_ended(tree: Vec<OwnedHandle>) {
    assert_eq!(tree.len(), 3);
    for handle in tree {
        // SAFETY: The handle belongs to an original fixture process and remains valid until drop.
        assert_eq!(
            unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
            WAIT_OBJECT_0
        );
    }
}

#[test]
fn initialization_fixture_tracks_client_version_only() {
    let fixture = golden::load("lc-meetings", "local_agent.json");
    let frames = &golden::case(&fixture, "codex-default")["request_frames"];
    let init = frames[0].as_str().unwrap();
    let expected = golden::current_client_frame(init);
    assert!(expected.contains(concat!("\"version\": \"", env!("CARGO_PKG_VERSION"), "\"")));
    assert_eq!(golden::current_client_frame(&expected), expected);
    let path = r#"{"cwd": "C:\\中文 目录", "version": "0.3.0"}"#;
    assert_eq!(golden::current_client_frame(path), path);
}
