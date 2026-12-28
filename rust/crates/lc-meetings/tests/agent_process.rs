#![cfg(windows)]

use std::collections::BTreeSet;
use std::fs;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::Result;
use lc_meetings::agent_catalog::local_agent_catalog;
use lc_meetings::agent_process::{
    AgentCancellationScope, AgentProcess, AgentProcessRequest, AgentProcessSpawner, MAX_LINE_BYTES,
    WindowsAgentProcessSpawner,
};
use lc_meetings::agent_wire::{agy_answer, initialize_codex};
use lc_meetings::chat::ChatClient;
use lc_meetings::local_agent::{
    LocalAgentClient, LocalAgentSettings, find_executable, local_agent_version,
};
use lc_meetings::worker::SummaryClient;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};

#[path = "support/fake_agent.rs"]
mod locator;

const LABEL: &str = "fixture";
const TIMEOUT: Duration = Duration::from_secs(5);

fn suppress_dialogs() {
    static STARTUP: Once = Once::new();
    STARTUP.call_once(|| {
        // SAFETY: This independent test executable sets the inherited process error mode.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        }
    });
}

fn open_process(pid: u32, access: u32) -> Option<OwnedHandle> {
    // SAFETY: This opens a non-inheritable handle to the given process ID.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: Successful OpenProcess supplies a new owned handle.
    Some(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn process_images() -> Vec<(u32, PathBuf)> {
    let mut ids = vec![0u32; 512];
    loop {
        let len = (ids.len() * size_of::<u32>()) as u32;
        let mut used = 0;
        // SAFETY: The buffer is writable for len bytes and used is a valid out-pointer.
        assert_ne!(
            unsafe { K32EnumProcesses(ids.as_mut_ptr(), len, &mut used) },
            0
        );
        if used < len {
            ids.truncate(used as usize / size_of::<u32>());
            break;
        }
        ids.resize(ids.len() * 2, 0);
    }
    let mut image = vec![0u16; 32768];
    ids.into_iter()
        .filter_map(|pid| {
            let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
            let mut len = image.len() as u32;
            // SAFETY: The process handle is live and the buffer holds len UTF-16 code units.
            let ok = unsafe {
                QueryFullProcessImageNameW(process.as_raw_handle(), 0, image.as_mut_ptr(), &mut len)
            };
            (ok != 0).then(|| {
                (
                    pid,
                    PathBuf::from(String::from_utf16_lossy(&image[..len as usize])),
                )
            })
        })
        .collect()
}

fn is_wer_fault(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("WerFault.exe") || name.eq_ignore_ascii_case("WerFaultSecure.exe")
    })
}

struct Fixture {
    root: PathBuf,
    executable: PathBuf,
    wer_before: BTreeSet<u32>,
    _serial: MutexGuard<'static, ()>,
}

impl Fixture {
    fn new() -> Self {
        suppress_dialogs();
        static SERIAL: Mutex<()> = Mutex::new(());
        let serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        let wer_before = process_images()
            .into_iter()
            .filter_map(|(pid, image)| is_wer_fault(&image).then_some(pid))
            .collect();
        let root = std::env::temp_dir().join(format!("lc-f2-test-{}", uuid::Uuid::new_v4()));
        let subdir = root.join("path with spaces 夹具");
        fs::create_dir_all(&subdir).unwrap();
        let executable = subdir.join("lc-fake-agent.exe");
        fs::copy(locator::fake_agent(), &executable).unwrap();
        Self {
            root,
            executable,
            wer_before,
            _serial: serial,
        }
    }

    fn request(&self, args: &[&str], timeout: Duration) -> AgentProcessRequest {
        AgentProcessRequest {
            executable: self.executable.clone(),
            arguments: args.iter().map(|arg| (*arg).to_owned()).collect(),
            label: LABEL.to_owned(),
            timeout,
        }
    }

    fn spawn(
        &self,
        mode: &str,
        timeout: Duration,
    ) -> (Arc<dyn AgentCancellationScope>, Box<dyn AgentProcess>) {
        let spawner = WindowsAgentProcessSpawner;
        let scope = spawner.cancellation_scope();
        let process = spawner
            .spawn(&self.request(&[mode], timeout), scope.clone())
            .unwrap();
        (scope, process)
    }

    fn settings(&self, agent: &str) -> LocalAgentSettings {
        LocalAgentSettings {
            agent: agent.into(),
            executable: self.executable.to_str().unwrap().into(),
            model: " 模型🫨 ".into(),
            system_prompt: "使用中文。".into(),
            reasoning_effort: "high".into(),
            timeout: TIMEOUT,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !thread::panicking() {
            let images = process_images();
            let unique_dir = self.root.file_name().unwrap();
            assert!(
                !images.iter().any(|(_, image)| image
                    .ancestors()
                    .any(|path| path.file_name() == Some(unique_dir))),
                "a process from the fixture tree survived"
            );
            assert!(
                images
                    .iter()
                    .all(|(pid, image)| !is_wer_fault(image) || self.wer_before.contains(pid)),
                "a new Windows Error Reporting process survived"
            );
        }
        if thread::panicking() {
            // Avoid a second panic if the failing test left a process still exiting.
            let _ = fs::remove_dir_all(&self.root);
        } else {
            fs::remove_dir_all(&self.root).expect("delete the isolated fixture directory");
        }
    }
}

fn tree_handles(process: &mut dyn AgentProcess) -> Vec<OwnedHandle> {
    (0..3)
        .map(|_| {
            let line = process.read_line().unwrap().unwrap();
            let line = std::str::from_utf8(&line).unwrap();
            let pid = line
                .trim()
                .strip_prefix("pid ")
                .unwrap()
                .parse::<u32>()
                .unwrap();
            open_process(pid, PROCESS_SYNCHRONIZE).expect("open the test process or descendant")
        })
        .collect()
}

fn assert_tree_ended(tree: &[OwnedHandle]) {
    for (index, process) in tree.iter().enumerate() {
        // SAFETY: The test retains a live handle to each original process, even after it exits.
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
            WAIT_OBJECT_0,
            "tree member {index}"
        );
    }
}

#[test]
fn test_agent_and_its_children_never_get_a_console_window() {
    let fixture = Fixture::new();
    let (_, mut pipe) = fixture.spawn("--fixture-console", TIMEOUT);
    let directory = pipe.directory().to_path_buf();
    assert_ne!(directory, fixture.executable.parent().unwrap());
    assert!(
        directory
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("yanchuan-agent-")
    );
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    pipe.send(b"agent response").unwrap();
    pipe.close_input().unwrap();
    assert_eq!(
        pipe.read_line().unwrap().as_deref(),
        Some(b"agent response".as_slice())
    );
    assert!(pipe.read_line().unwrap().is_none());
    assert_eq!(pipe.wait().unwrap(), 0);
    pipe.close(true);
    assert_eq!(pipe.stderr_tail(), b"diagnostic");
    assert!(!directory.exists());
}

#[test]
fn test_cancellation_terminates_cli_with_pending_stdin() {
    let fixture = Fixture::new();
    let (cancel, mut pipe) = fixture.spawn("--fixture-tree", TIMEOUT);
    let tree = tree_handles(pipe.as_mut());
    for process in &tree {
        // SAFETY: Each handle refers to one running process in the fixture tree.
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
    }
    pipe.send(&vec![b'x'; 512 * 1024]).unwrap();
    let started = Instant::now();
    thread::scope(|threads| {
        threads.spawn(move || {
            thread::sleep(Duration::from_millis(75));
            cancel.cancel();
            cancel.cancel();
        });
        let error = pipe.read_line().unwrap_err();
        assert_eq!(error.code, "cancelled");
        assert_eq!(error.message, "已取消本地 Agent 查询。");
    });
    pipe.close(false);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_tree_ended(&tree);
}

#[test]
fn grace_and_drop_reap_descendants_even_after_the_main_process_exits() {
    let fixture = Fixture::new();
    // On a successful protocol completion, the caller may close immediately while every
    // descendant is still live. The grace interval expires, then the whole job is reaped.
    let (_, mut pipe) = fixture.spawn("--fixture-tree", TIMEOUT);
    let tree = tree_handles(pipe.as_mut());
    pipe.close(true);
    assert_tree_ended(&tree);

    // A child can outlive the main process and still keep stdout open.
    let (_, mut pipe) = fixture.spawn("--fixture-tree-exit", TIMEOUT);
    let tree = tree_handles_after_parent_exit(pipe.as_mut());
    assert_eq!(pipe.wait().unwrap(), 0);
    drop(pipe);
    assert_tree_ended(&tree);
}

fn tree_handles_after_parent_exit(process: &mut dyn AgentProcess) -> Vec<OwnedHandle> {
    // The root may already have exited by the time the first line is consumed.
    let first = process.read_line().unwrap().unwrap();
    assert!(first.starts_with(b"pid "));
    (0..2)
        .map(|_| {
            let line = process.read_line().unwrap().unwrap();
            let pid = std::str::from_utf8(&line)
                .unwrap()
                .trim()
                .strip_prefix("pid ")
                .unwrap()
                .parse::<u32>()
                .unwrap();
            open_process(pid, PROCESS_SYNCHRONIZE).expect("open a live descendant")
        })
        .collect()
}

#[test]
fn close_releases_a_stdout_worker_with_a_full_queue() {
    let fixture = Fixture::new();
    let (_, mut pipe) = fixture.spawn("--fixture-flood", TIMEOUT);
    assert_eq!(pipe.read_line().unwrap().unwrap(), b"first\n");
    thread::sleep(Duration::from_millis(75));
    let started = Instant::now();
    pipe.close(false);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn timeout_is_total_and_reaps_hung_child() {
    let fixture = Fixture::new();
    let timeout = Duration::from_millis(700);
    let (_, mut pipe) = fixture.spawn("--fixture-heartbeat", timeout);
    let mut read = 0;
    let started = Instant::now();
    loop {
        match pipe.read_line() {
            Ok(Some(line)) => {
                assert_eq!(line, b"heartbeat\n");
                read += 1;
            }
            Ok(None) => panic!("fixture exited before timeout"),
            Err(error) => {
                assert_eq!(error.message, "fixture 等待超时，请重试");
                break;
            }
        }
    }
    assert!(read > 1);
    assert!(started.elapsed() < Duration::from_secs(2));
    pipe.close(false);

    let (_, mut pipe) = fixture.spawn("--fixture-hang", timeout);
    assert_eq!(pipe.read_line().unwrap().unwrap(), b"first\n");
    assert_eq!(pipe.wait().unwrap_err().message, "fixture 等待超时，请重试");
    pipe.close(false);
}

#[test]
fn line_limit_counts_lf_and_rejects_the_first_extra_byte() {
    let fixture = Fixture::new();
    let (_, mut exact) = fixture.spawn("--fixture-exact-line", TIMEOUT);
    let line = exact.read_line().unwrap().unwrap();
    assert_eq!(line.len(), MAX_LINE_BYTES);
    assert_eq!(line.last(), Some(&b'\n'));
    assert!(exact.read_line().unwrap().is_none());
    assert_eq!(exact.wait().unwrap(), 0);

    let (_, mut overflow) = fixture.spawn("--fixture-oversize", TIMEOUT);
    let error = overflow.read_line().unwrap_err();
    assert_eq!(error.code, "summary_error");
    assert_eq!(error.message, "fixture 返回的事件过大");
}

#[test]
fn wire_skips_invalid_utf8_and_invalid_json_and_reads_final_unterminated_line() {
    let fixture = Fixture::new();
    let (_, mut pipe) = fixture.spawn("--fixture-stream-errors", TIMEOUT);
    assert_eq!(
        agy_answer(pipe.as_mut(), "prompt", &mut |_| panic!("unexpected delta")).unwrap(),
        "body"
    );
    pipe.close(true);

    let (_, mut pipe) = fixture.spawn("--fixture-half-line", TIMEOUT);
    let error = agy_answer(pipe.as_mut(), "prompt", &mut |_| {}).unwrap_err();
    assert_eq!(
        error.message,
        "fixture 未返回有效结果，请检查命令行登录与模型配置后重试"
    );
    pipe.close(false);

    let (_, mut pipe) = fixture.spawn("--fixture-early-exit", TIMEOUT);
    let error = initialize_codex(pipe.as_mut())
        .err()
        .expect("Codex must reject early EOF");
    assert_eq!(
        error.message,
        "fixture 未返回有效结果，请检查命令行登录与模型配置后重试"
    );
}

#[test]
fn nonzero_exit_and_broken_stdin_expose_only_classified_errors() {
    let fixture = Fixture::new();
    for (mode, expected) in [
        ("--fixture-nonzero", "请先在 fixture 命令行中登录，再重试"),
        (
            "--fixture-close-input",
            "fixture 已达到用量或速率限制，请稍后重试",
        ),
    ] {
        let (_, mut pipe) = fixture.spawn(mode, TIMEOUT);
        let error = agy_answer(pipe.as_mut(), &"x".repeat(512 * 1024), &mut |_| {}).unwrap_err();
        assert_eq!(error.code, "summary_error");
        assert_eq!(error.message, expected);
        assert!(!error.message.contains("sk-test-fake-01"));
        pipe.close(false);
    }
}

#[test]
fn crash_is_silent_and_process_exits_with_the_exception_code() {
    let fixture = Fixture::new();
    let (_, mut pipe) = fixture.spawn("--fixture-crash", TIMEOUT);
    assert!(pipe.read_line().unwrap().is_none());
    assert_eq!(pipe.wait().unwrap() as u32, 0xe000_0021);
    pipe.close(false);
    thread::sleep(Duration::from_millis(150));
}

#[test]
fn stderr_is_drained_concurrently_and_keeps_only_the_latest_32_kib() {
    let fixture = Fixture::new();
    let (_, mut pipe) = fixture.spawn("--fixture-stderr", TIMEOUT);
    assert!(pipe.read_line().unwrap().is_none());
    assert_eq!(pipe.wait().unwrap(), 0);
    let tail = pipe.stderr_tail();
    assert_eq!(tail.len(), 32 * 1024);
    assert!(tail[..tail.len() - 4].iter().all(|&byte| byte == b'b'));
    assert!(tail.ends_with(b"tail"));
}

#[test]
fn command_line_preserves_empty_arguments_quotes_backslashes_and_unicode() {
    let fixture = Fixture::new();
    let spawner = WindowsAgentProcessSpawner;
    let args = ["", "a b", "end with slash\\", r#"a"b\"c\\"#, "模型🫨"];
    let request = fixture.request(&[&["--fixture-argv"][..], &args].concat(), TIMEOUT);
    let mut pipe = spawner
        .spawn(&request, spawner.cancellation_scope())
        .unwrap();
    let line = pipe.read_line().unwrap().unwrap();
    assert_eq!(serde_json::from_slice::<Vec<String>>(&line).unwrap(), args);
    assert_eq!(pipe.wait().unwrap(), 0);
}

#[test]
fn fixture_modes_are_available_through_standard_cli_arguments() {
    let fixture = Fixture::new();
    let output = Command::new(&fixture.executable)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("--version")
        .env("LC_FAKE_AGENT_MODE", "--fixture-half-line")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{\"event\":");
    assert!(output.stderr.is_empty());
}

#[test]
fn fake_agent_supports_real_version_catalog_summary_and_chat_paths() {
    let fixture = Fixture::new();
    let spawner = Arc::new(WindowsAgentProcessSpawner);
    for (agent, expected) in [("codex", "configured"), ("agy", "my-current")] {
        let settings = fixture.settings(agent);
        assert_eq!(
            local_agent_version(&settings, spawner.as_ref(), spawner.cancellation_scope()).unwrap(),
            "0.1.0"
        );
        let scope = spawner.cancellation_scope();
        let catalog =
            local_agent_catalog(&settings, true, spawner.as_ref(), scope.clone()).unwrap();
        assert_eq!(catalog.default_model, expected);
        assert_eq!(catalog.models.len(), 2);
        assert!(catalog.warning.is_empty());
        let catalog = local_agent_catalog(&settings, false, spawner.as_ref(), scope).unwrap();
        assert_eq!(catalog.default_model, expected);
        assert!(catalog.models.is_empty());
        let client = LocalAgentClient::new(settings, spawner.clone()).unwrap();
        let mut deltas = Vec::new();
        let messages = [lc_meetings::chat::ChatMessageInput {
            role: "user".into(),
            content: "试验".into(),
        }];
        let answer = client
            .stream_chat(
                &messages,
                &AtomicBool::new(false),
                Some(&mut |text| deltas.push(text.to_owned())),
                "r1",
            )
            .unwrap();
        assert_eq!(answer, "合成结果");
        assert_eq!(deltas, ["合成"]);
        assert_eq!(client.generate("summary input").unwrap(), "合成结果");
    }
}

struct HangingSpawner(mpsc::Sender<()>);

impl AgentProcessSpawner for HangingSpawner {
    fn cancellation_scope(&self) -> Arc<dyn AgentCancellationScope> {
        WindowsAgentProcessSpawner.cancellation_scope()
    }

    fn spawn(
        &self,
        request: &AgentProcessRequest,
        scope: Arc<dyn AgentCancellationScope>,
    ) -> Result<Box<dyn AgentProcess>> {
        let request = AgentProcessRequest {
            executable: request.executable.clone(),
            arguments: vec!["--fixture-tree".into()],
            label: request.label.clone(),
            timeout: request.timeout,
        };
        let process = WindowsAgentProcessSpawner.spawn(&request, scope)?;
        self.0.send(()).unwrap();
        Ok(process)
    }
}

#[test]
fn caller_cancellation_interrupts_a_client_wait_inside_the_spawner_interface() {
    let fixture = Fixture::new();
    let (ready, started) = mpsc::channel();
    let client =
        LocalAgentClient::new(fixture.settings("codex"), Arc::new(HangingSpawner(ready))).unwrap();
    let cancelled = AtomicBool::new(false);
    thread::scope(|threads| {
        let signal = &cancelled;
        threads.spawn(move || {
            started.recv_timeout(TIMEOUT).unwrap();
            thread::sleep(Duration::from_millis(75));
            signal.store(true, Ordering::Release);
        });
        let error = client.stream_chat(&[], &cancelled, None, "r1").unwrap_err();
        assert_eq!(error.code, "cancelled");
    });
}

struct CancelDuringAttach(Arc<dyn AgentCancellationScope>);

impl AgentCancellationScope for CancelDuringAttach {
    fn cancel(&self) {
        self.0.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    fn attach(&self, abort: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
        self.0.cancel();
        self.0.attach(abort)
    }

    fn detach(&self) {
        self.0.detach();
    }
}

#[test]
fn cancellation_between_create_process_and_attach_reaps_the_suspended_process() {
    let fixture = Fixture::new();
    let spawner = WindowsAgentProcessSpawner;
    let scope = Arc::new(CancelDuringAttach(spawner.cancellation_scope()));
    let error = spawner
        .spawn(&fixture.request(&["--fixture-tree"], TIMEOUT), scope)
        .err()
        .expect("cancellation should win before the initial resume");
    assert_eq!(error.code, "cancelled");
}

#[test]
fn path_lookup_uses_only_absolute_executables_and_python_fallback_order() {
    const CHILD: &str = "LC_F2_PATH_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        suppress_dialogs();
        let root = PathBuf::from(root);
        let mut settings = LocalAgentSettings {
            agent: "codex".into(),
            executable: String::new(),
            model: String::new(),
            system_prompt: "system".into(),
            reasoning_effort: "default".into(),
            timeout: TIMEOUT,
        };
        let path_match = root.join(r"path\codex.exe");
        assert_eq!(find_executable(&settings).unwrap(), path_match);
        fs::remove_file(path_match).unwrap();
        let primary = root.join(
            r"roaming\npm\node_modules\@openai\codex\vendor\x86_64-pc-windows-msvc\bin\codex.exe",
        );
        assert_eq!(find_executable(&settings).unwrap(), primary);
        fs::remove_file(primary).unwrap();
        assert_eq!(find_executable(&settings).unwrap(), root.join(
            r"roaming\npm\node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe"));
        settings.agent = "agy".into();
        assert_eq!(
            find_executable(&settings).unwrap(),
            root.join(r"local\agy\bin\agy.exe")
        );
        settings.executable = r"  ~/agent.EXE  ".into();
        assert_eq!(
            find_executable(&settings).unwrap(),
            root.join(r"profile\agent.EXE")
        );
        settings.executable = format!(
            r"~\{}",
            root.join("path with spaces 夹具/lc-fake-agent.exe")
                .display()
        );
        assert_eq!(
            find_executable(&settings).unwrap_err().message,
            "请选择有效的 agy.exe 完整路径"
        );
        settings.executable = "agy.exe".into();
        assert_eq!(
            find_executable(&settings).unwrap_err().message,
            "请选择有效的 agy.exe 完整路径"
        );
        settings.executable = root.join("rejected.cmd").to_str().unwrap().into();
        assert_eq!(
            find_executable(&settings).unwrap_err().message,
            "请选择有效的 agy.exe 完整路径"
        );
        return;
    }

    let fixture = Fixture::new();
    for relative in [
        r"path\codex.exe",
        r"local\agy\bin\agy.exe",
        r"roaming\npm\node_modules\@openai\codex\vendor\x86_64-pc-windows-msvc\bin\codex.exe",
        r"roaming\npm\node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe",
        r"profile\agent.EXE",
        "rejected.cmd",
        r"first\codex.exe.cmd",
    ] {
        let path = fixture.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(&fixture.executable, path).unwrap();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "--exact",
            "path_lookup_uses_only_absolute_executables_and_python_fallback_order",
        ])
        .env(CHILD, &fixture.root)
        .env(
            "PATH",
            std::env::join_paths([fixture.root.join("first"), fixture.root.join("path")]).unwrap(),
        )
        .env("PATHEXT", ".EXE;.CMD")
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .env("LOCALAPPDATA", fixture.root.join("local"))
        .env("APPDATA", fixture.root.join("roaming"))
        .env("USERPROFILE", fixture.root.join("profile"))
        .env("HOMEDRIVE", "Q:")
        .env("HOMEPATH", r"\unused")
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated path assertions failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn path_lookup_home_drive_fallback_and_missing_program() {
    const CHILD: &str = "LC_FFIX_HOME_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let mut settings = LocalAgentSettings {
            agent: "codex".into(),
            executable: r"~\agent.exe".into(),
            model: String::new(),
            system_prompt: "system".into(),
            reasoning_effort: "default".into(),
            timeout: TIMEOUT,
        };
        if std::env::var_os("HOMEPATH").is_none() {
            assert_eq!(
                find_executable(&settings).unwrap_err().message,
                "请选择有效的 codex.exe 完整路径"
            );
            return;
        }
        assert_eq!(find_executable(&settings).unwrap(), root.join("agent.exe"));
        settings.executable = format!(r"~\{}", root.join("agent.exe").display());
        assert_eq!(
            find_executable(&settings).unwrap_err().message,
            "请选择有效的 codex.exe 完整路径"
        );
        settings.executable.clear();
        assert_eq!(
            find_executable(&settings).unwrap_err().message,
            "未找到 codex.exe，请在 AI 配置中填写命令行程序路径"
        );
        return;
    }
    let fixture = Fixture::new();
    fs::copy(&fixture.executable, fixture.root.join("agent.exe")).unwrap();
    let drive = fixture.root.components().next().unwrap().as_os_str();
    let home_path = fixture.root.strip_prefix(drive).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "--exact",
            "path_lookup_home_drive_fallback_and_missing_program",
        ])
        .env(CHILD, &fixture.root)
        .env_remove("USERPROFILE")
        .env("HOMEDRIVE", drive)
        .env("HOMEPATH", home_path)
        .env("PATH", "")
        .env_remove("APPDATA")
        .env_remove("LOCALAPPDATA")
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .current_dir(&fixture.root);
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "isolated home assertions failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let output = command.env_remove("HOMEPATH").output().unwrap();
    assert!(
        output.status.success(),
        "isolated missing HOMEPATH assertions failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}
#[test]
fn summary_cancellable_interrupts_active_agent_and_reaps_process_tree() {
    let fixture = Fixture::new();
    let (ready, started) = mpsc::channel();
    let client =
        LocalAgentClient::new(fixture.settings("codex"), Arc::new(HangingSpawner(ready))).unwrap();
    let cancelled = AtomicBool::new(false);
    thread::scope(|threads| {
        let signal = &cancelled;
        threads.spawn(move || {
            started.recv_timeout(TIMEOUT).unwrap();
            signal.store(true, Ordering::Release);
        });
        let error = client
            .summarize_cancellable("会议", &[], "", &cancelled)
            .unwrap_err();
        assert_eq!(error.code, "cancelled");
        assert_eq!(error.message, "已取消本地 Agent 查询。");
    });
}
