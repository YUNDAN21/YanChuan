#![cfg(windows)]

#[path = "../../lc-meetings/tests/support/fake_agent.rs"]
mod fake_agent;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use crossbeam_channel::Receiver;
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::MeetingStore;
use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};

const TIMEOUT: Duration = Duration::from_secs(5);
static RUN: AtomicUsize = AtomicUsize::new(0);

struct Backend {
    child: Child,
    input: Option<ChildStdin>,
    output: Receiver<Value>,
    drop_output: mpsc::Sender<()>,
    reader: Option<thread::JoinHandle<()>>,
    root: PathBuf,
}

impl Backend {
    fn start(tree: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "lc-h1-agent-{}-{}",
            std::process::id(),
            RUN.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_yanchuan-backend"));
        command
            .arg("--root")
            .arg(&root)
            .env_remove("LC_FAKE_AGENT_MODE")
            .stdout(Stdio::piped())
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        if tree {
            command.env("LC_FAKE_AGENT_MODE", "--fixture-tree");
        }
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (send, output) = crossbeam_channel::unbounded();
        let (drop_output, drop_requested) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                let Some(Ok(line)) = lines.next() else { return };
                let response: Value = serde_json::from_str(&line).unwrap();
                assert!(!line.contains("sk-test-fake-01"));
                if send.send(response.clone()).is_err() {
                    return;
                }
                if response["id"] == "disconnect" {
                    drop_requested.recv_timeout(TIMEOUT).unwrap();
                    return;
                }
            }
        });
        Self {
            child,
            input,
            output,
            drop_output,
            reader: Some(reader),
            root,
        }
    }

    fn send(&mut self, id: &str, method: &str, params: Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(
            input,
            "{}",
            json!({"id": id, "method": method, "params": params})
        )
        .unwrap();
        input.flush().unwrap();
    }

    fn response(&self, id: &str) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let row = self.output.recv_deadline(deadline).unwrap();
            if row["id"] == id {
                return row;
            }
        }
    }

    fn join_reader(&mut self) {
        self.reader.take().unwrap().join().unwrap();
    }

    fn disconnect_output(&mut self) {
        self.send("disconnect", "snapshot", json!({}));
        assert!(self.response("disconnect")["result"].is_object());
        self.drop_output.send(()).unwrap();
        self.join_reader();
        self.send("trigger", "snapshot", json!({}));
    }

    fn finish(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "backend did not exit");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success());
        if self.reader.is_some() {
            self.join_reader();
        }
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(!stderr.contains("sk-test-fake-01") && !stderr.contains("Backend panic"));
    }

    fn agent_path(&self) -> PathBuf {
        let name = self.root.file_name().unwrap().to_str().unwrap();
        self.root.join(format!("{name}.exe"))
    }

    fn fake_agent(&self) -> PathBuf {
        let target = self.agent_path();
        fs::copy(fake_agent::fake_agent(), &target).unwrap();
        target
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.drop_output.send(());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn processes_matching(predicate: impl Fn(&Path) -> bool) -> Vec<(u32, OwnedHandle)> {
    let mut pids = [0u32; 8192];
    let bytes = std::mem::size_of_val(&pids) as u32;
    let mut written = 0;
    // SAFETY: The array is writable for bytes, and written is a valid out pointer.
    assert_ne!(
        unsafe { K32EnumProcesses(pids.as_mut_ptr(), bytes, &mut written) },
        0
    );
    assert!(written < bytes, "process buffer was exhausted");
    pids[..written as usize / std::mem::size_of::<u32>()]
        .iter()
        .filter_map(|&pid| {
            // SAFETY: OpenProcess returns a new handle or null. No handle is inherited.
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                return None;
            }
            // SAFETY: handle is a new owned process handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(handle.cast()) };
            let mut image = [0u16; 2048];
            let mut len = image.len() as u32;
            // SAFETY: The handle is live and the buffer holds len UTF-16 code units.
            let success = unsafe {
                QueryFullProcessImageNameW(
                    handle.as_raw_handle().cast(),
                    0,
                    image.as_mut_ptr(),
                    &mut len,
                )
            };
            if success == 0 {
                return None;
            }
            let path = String::from_utf16_lossy(&image[..len as usize]);
            predicate(Path::new(&path)).then_some((pid, handle))
        })
        .collect()
}

fn crash_reporters() -> Vec<u32> {
    processes_matching(|image| {
        image
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("WerFault.exe")
                    || name.eq_ignore_ascii_case("WerFaultSecure.exe")
            })
    })
    .into_iter()
    .map(|(pid, _)| pid)
    .collect()
}

fn wait_for_tree(executable: &Path) -> Vec<(u32, OwnedHandle)> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let tree = processes_matching(|image| image.file_name() == executable.file_name());
        if tree.len() == 3 {
            for (_, process) in &tree {
                // SAFETY: The OwnedHandle keeps the process handle valid across the wait.
                assert_eq!(
                    unsafe { WaitForSingleObject(process.as_raw_handle().cast(), 0) },
                    WAIT_TIMEOUT
                );
            }
            return tree;
        }
        assert!(
            Instant::now() < deadline,
            "fake agent never spawned both descendants"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

fn assert_reaped(handles: Vec<(u32, OwnedHandle)>) {
    for (_, process) in handles {
        // SAFETY: The OwnedHandle keeps the process handle valid across the wait.
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle().cast(), 2000) },
            WAIT_OBJECT_0
        );
    }
}

#[test]
fn agent_version_and_catalog_use_the_query_queue() {
    let mut backend = Backend::start(false);
    let executable = backend.fake_agent();
    backend.send(
        "version",
        "profiles.agent_version",
        json!({"connection":"codex","executable":executable}),
    );
    assert_eq!(backend.response("version")["result"], "0.1.0");
    backend.send(
        "codex",
        "profiles.agent_catalog",
        json!({"connection":"codex","executable":executable}),
    );
    let codex = backend.response("codex")["result"].clone();
    assert_eq!(codex["default_model"], "configured");
    assert_eq!(codex["models"].as_array().unwrap().len(), 2);
    assert_eq!(codex["models"][0]["id"], "recommended");
    backend.send(
        "agy",
        "profiles.agent_catalog",
        json!({"connection":"agy","executable":executable,"include_models":[]}),
    );
    let agy = backend.response("agy")["result"].clone();
    assert_eq!(agy["default_model"], "my-current");
    assert_eq!(agy["models"], json!([]));
    backend.send("shutdown", "shutdown", json!({}));
    assert_eq!(
        backend.response("shutdown")["result"],
        json!({"closed":true})
    );
    backend.finish();
}

#[test]
fn shutdown_eof_and_output_loss_cancel_agent_queries_and_reap_the_tree() {
    let before = crash_reporters();
    for stop in ["shutdown", "eof", "broken-pipe"] {
        let mut backend = Backend::start(true);
        let executable = backend.fake_agent();
        let params = json!({"connection":"codex","executable":executable});
        backend.send("running", "profiles.agent_version", params.clone());
        let handles = wait_for_tree(&executable);
        backend.send("queued", "profiles.agent_catalog", params);
        let start_stop = Instant::now();
        match stop {
            "shutdown" => backend.send("shutdown", "shutdown", json!({})),
            "eof" => {
                drop(backend.input.take());
            }
            _ => backend.disconnect_output(),
        }
        assert_reaped(handles);
        if stop == "shutdown" {
            let deadline = Instant::now() + TIMEOUT;
            let mut cancellation = Vec::new();
            let mut closed = false;
            while cancellation.len() != 2 || !closed {
                let row = backend.output.recv_deadline(deadline).unwrap();
                if row["id"] == "shutdown" {
                    assert_eq!(row["result"]["closed"], true);
                    closed = true;
                } else {
                    assert_eq!(
                        row["error"],
                        json!({"code":"cancelled","message":"已取消本地 Agent 查询。"})
                    );
                    cancellation.push(row["id"].as_str().unwrap().to_owned());
                }
            }
            assert_eq!(cancellation, ["running", "queued"]);
        }
        backend.finish();
        assert!(start_stop.elapsed() < TIMEOUT);
        assert!(processes_matching(|image| image.file_name() == executable.file_name()).is_empty());
    }
    assert!(
        crash_reporters()
            .into_iter()
            .all(|pid| before.contains(&pid))
    );
}

#[test]
fn shutdown_eof_and_output_loss_reap_chat_agents_and_persist_interruption() {
    for stop in ["shutdown", "eof", "broken-pipe"] {
        let mut backend = Backend::start(true);
        let directory = open_agent_meeting(&mut backend, "codex");
        backend.send("ask", "chat.send", json!({"question":"发生了什么？"}));
        let request = backend.response("ask")["result"]["request_id"].clone();
        assert!(request.is_string());
        let handles = wait_for_tree(&backend.agent_path());
        match stop {
            "shutdown" => backend.send("shutdown", "shutdown", json!({})),
            "eof" => {
                drop(backend.input.take());
            }
            _ => backend.disconnect_output(),
        }
        assert_reaped(handles);
        if stop == "shutdown" {
            assert_eq!(backend.response("shutdown")["result"]["closed"], true);
        }
        backend.finish();
        let history = lc_meetings::chat::ChatHistory::open(&directory).unwrap();
        let messages = history.messages().unwrap();
        let answer = messages.last().unwrap();
        assert_eq!(answer.request_id, request.as_str().unwrap());
        assert_eq!(answer.status, "interrupted");
        assert_eq!(answer.error, "应用已退出，请重新发送");
    }
}

#[test]
fn shutdown_reaps_summary_agent_before_drain_deadline() {
    let mut backend = Backend::start(true);
    let directory = open_agent_meeting(&mut backend, "codex");
    backend.send("summarize", "summary.request", json!({}));
    assert_eq!(backend.response("summarize")["result"], true);
    let handles = wait_for_tree(&backend.agent_path());
    backend.send("shutdown", "shutdown", json!({}));
    assert_reaped(handles);
    assert_eq!(backend.response("shutdown")["result"]["closed"], true);
    backend.finish();
    let store = MeetingStore::open(&directory).unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    assert!(store.summaries().unwrap().is_empty());
}

#[test]
fn agent_chat_preview_precedes_terminal_update_on_jsonl() {
    for connection in ["codex", "agy"] {
        let mut backend = Backend::start(false);
        open_agent_meeting(&mut backend, connection);
        fs::write(
            backend.agent_path().with_extension("reply.json"),
            json!({"text":"周五验收。","citations":[0]}).to_string(),
        )
        .unwrap();
        backend.send("ask", "chat.send", json!({"question":"何时验收？"}));

        let deadline = Instant::now() + TIMEOUT;
        let mut request = None;
        let mut previews = Vec::new();
        let mut finished = None;
        while request.is_none() || finished.is_none() {
            let row = backend.output.recv_deadline(deadline).unwrap();
            if row["id"] == "ask" {
                assert!(row["error"].is_null());
                request = Some(row["result"].clone());
            } else if row["name"] == "chat.preview" {
                previews.push(row);
            } else if row["name"] == "chat.updated"
                && row["payload"]["messages"][1]["status"] != "pending"
            {
                finished = Some(row);
            }
        }
        let request = request.unwrap();
        let finished = finished.unwrap();
        assert_eq!(previews.len(), 1);
        let preview = &previews[0];
        assert_eq!(
            preview["payload"],
            json!({
                "meeting_id":request["meeting_id"], "request_id":request["request_id"],
                "text":"周五验收。", "revision":1
            })
        );
        assert!(preview["seq"].as_u64().unwrap() < finished["seq"].as_u64().unwrap());
        let message = &finished["payload"]["messages"][1];
        assert_eq!(message["request_id"], request["request_id"]);
        assert_eq!(message["status"], "completed");
        assert_eq!(message["text"], "周五验收。\n\n来源：[00:00:00–00:00:01]");
        backend.send("list", "chat.list", json!({}));
        let list = backend.response("list")["result"].clone();
        assert!(list["preview"].is_null());
        assert_eq!(list["messages"][1], *message);
        backend.send("shutdown", "shutdown", json!({}));
        assert_eq!(backend.response("shutdown")["result"]["closed"], true);
        backend.finish();
        assert!(
            processes_matching(|image| image.file_name() == backend.agent_path().file_name())
                .is_empty()
        );
    }
}

fn open_agent_meeting(backend: &mut Backend, connection: &str) -> PathBuf {
    let executable = backend.fake_agent();
    let store = MeetingStore::create(&backend.root.join("data/meetings"), "退出测试").unwrap();
    store.append("source", 0.0, 1.0, "会议内容").unwrap();
    let directory = store.directory().to_owned();
    store.close().unwrap();
    backend.send(
        "configure",
        "profiles.save",
        json!({
            "profiles":[{"id":"local","name":"local","connection":connection,"executable":executable}],
            "selected_id":"local"
        }),
    );
    assert_eq!(backend.response("configure")["result"], true);
    backend.send("open", "meetings.open", json!({"directory":directory}));
    assert!(backend.response("open")["error"].is_null());
    directory
}
