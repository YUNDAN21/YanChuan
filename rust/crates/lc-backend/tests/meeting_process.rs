#![cfg(windows)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, bounded, unbounded};
use lc_meetings::MeetingStore;
use serde_json::{Value, json};

const KEY: &str = "sk-test-fake-01";
const WAIT: Duration = Duration::from_secs(6);

struct Backend {
    child: Child,
    root: PathBuf,
    next_id: i64,
    rows: Receiver<Value>,
    reader: Option<thread::JoinHandle<()>>,
    events: Vec<Value>,
}

impl Backend {
    fn start() -> Self {
        let root = std::env::temp_dir().join(format!("lc-h1-meetings-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_yanchuan-backend"))
            .arg("--root")
            .arg(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (send, rows) = unbounded();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let line = line.unwrap();
                let row: Value = serde_json::from_str(&line).unwrap();
                let trusted = row["name"] == "configuration"
                    || row.get("result").is_some_and(|r| {
                        r.get("configuration").is_some() || r.get("api_profiles").is_some()
                    });
                assert!(trusted || !line.contains(KEY), "secret in protocol output");
                if send.send(row).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            root,
            next_id: 1,
            rows,
            reader: Some(reader),
            events: Vec::new(),
        }
    }

    fn response(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(
            input,
            "{}",
            json!({"id":id,"method":method,"params":params})
        )
        .unwrap();
        input.flush().unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            let row = self.rows.recv_deadline(deadline).unwrap();
            if row["id"] == id {
                return row;
            }
            self.push_event(row);
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let response = self.response(method, params);
        assert!(
            response.get("error").is_none(),
            "{method}: {}",
            response["error"]
        );
        response["result"].clone()
    }

    fn push_event(&mut self, row: Value) {
        let seq = self
            .events
            .last()
            .map_or(1, |e| e["seq"].as_i64().unwrap() + 1);
        assert_eq!(row["type"], "event");
        assert_eq!(row["seq"], seq);
        self.events.push(row);
    }

    fn event(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(event) = self.events.iter().find(|event| predicate(event)) {
                return event.clone();
            }
            let next = self.rows.recv_deadline(deadline).unwrap();
            self.push_event(next);
        }
    }

    fn shutdown(&mut self) {
        assert_eq!(self.call("shutdown", json!({})), json!({"closed":true}));
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline, "child did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        self.reader.take().unwrap().join().unwrap();
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(!stderr.contains(KEY) && !stderr.contains("Backend panic"));
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Http {
    address: std::net::SocketAddr,
    requests: Receiver<Value>,
    release_compression: crossbeam_channel::Sender<()>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Http {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let (sent, requests) = unbounded();
        let (release_compression, compression_gate) = bounded(1);
        let stop = Arc::new(AtomicBool::new(false));
        let worker = thread::spawn({
            let stop = stop.clone();
            move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream.set_read_timeout(Some(WAIT)).unwrap();
                            stream.set_write_timeout(Some(WAIT)).unwrap();
                            let body = read_request(&mut stream);
                            let user =
                                body["messages"].as_array().unwrap().last().unwrap()["content"]
                                    .as_str()
                                    .unwrap();
                            let text = if user.contains("older_chat_messages") {
                                sent.send(body.clone()).unwrap();
                                compression_gate.recv_timeout(WAIT).unwrap();
                                "已核对周五验收".into()
                            } else {
                                sent.send(body.clone()).unwrap();
                                if user.contains("查阅任务（JSON）：") {
                                    json!({"text":"周五完成。[00:00:03]","citations":[0]})
                                        .to_string()
                                } else {
                                    "## 讨论\n安排周五验收。".into()
                                }
                            };
                            let body = json!({"choices":[{"finish_reason":"stop","message":{"content":text}}]}).to_string();
                            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("loopback server failed: {error}"),
                    }
                }
            }
        });
        Self {
            address,
            requests,
            release_compression,
            stop,
            worker: Some(worker),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    fn received(&self) -> Value {
        self.requests.recv_timeout(WAIT).unwrap()
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.release_compression.try_send(());
        let joined = self.worker.take().unwrap().join();
        if !thread::panicking() {
            joined.unwrap();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Value {
    let mut input = BufReader::new(stream);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    assert!(line.starts_with("POST /v1/chat/completions "));
    let mut length = None;
    let mut auth = false;
    loop {
        line.clear();
        assert!(input.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (header, value) = line.split_once(':').unwrap();
        if header.eq_ignore_ascii_case("Content-Length") {
            length = Some(value.trim().parse().unwrap());
        }
        if header.eq_ignore_ascii_case("Authorization") {
            auth = value.trim().strip_prefix("Bearer ") == Some(KEY);
        }
    }
    assert!(auth, "missing fixture authentication");
    let mut body = vec![0; length.unwrap()];
    input.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn meeting(root: &Path, title: &str, source: &str) -> PathBuf {
    let meeting = MeetingStore::create(&root.join("data/meetings"), title).unwrap();
    meeting.append("sample", 3.0, 6.0, source).unwrap();
    let directory = meeting.directory().to_path_buf();
    meeting.close().unwrap();
    directory
}

#[test]
fn test_real_process_rename_full_copy_and_chat_events() {
    let http = Http::start();
    let mut backend = Backend::start();
    let record = "周五完成验收。".repeat(2000);
    let directory = meeting(&backend.root, "原会议", &record);
    let other = meeting(&backend.root, "另一场", "其他议题。");
    let hello = backend.call("hello", json!({}));
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["snapshot"]["sequence"], 0);
    assert_eq!(
        backend.call("chat.list", json!({})),
        json!({"meeting_id":null,"messages":[]})
    );
    assert!(backend.call("chat.usage", json!({}))["meeting_id"].is_null());
    assert_eq!(backend.call("summary.request", json!({})), false);

    assert_eq!(backend.call("profiles.save", json!({
        "profiles":[{"id":"fixture","name":"fixture","model":"fixture","api_key":KEY,"base_url":http.base_url()}],
        "selected_id":"fixture"
    })), true);
    let defaults = backend.call("templates.defaults", json!({}));
    assert_eq!(defaults[0]["id"], "general");
    assert_eq!(
        backend.call(
            "templates.save",
            json!({"templates":defaults,"selected_id":"meeting"})
        ),
        true
    );
    backend.call("schedule.set", json!({"minutes":5,"automatic":false}));

    let opened = backend.call("meetings.open", json!({"directory":directory}));
    let id = opened["metadata"]["id"].clone();
    assert_eq!(
        backend.call("meetings.rename", json!({"title":"中文新会议"}))["title"],
        "中文新会议"
    );
    assert_eq!(
        backend.call("meetings.content", json!({}))["text"]
            .as_str()
            .unwrap()
            .matches("周五完成验收。")
            .count(),
        2000
    );
    backend.call(
        "chat.configure",
        json!({"api_profile_id":"fixture","context_tokens":1000000}),
    );
    let mismatch = backend.response("chat.context.reset", json!({"meeting_id":"wrong"}));
    assert_eq!(
        mismatch["error"]["message"],
        "当前会议已切换，请重新打开上下文设置"
    );
    let context = backend.call("chat.context.reset", json!({"meeting_id":id}));
    assert!(context.get("range_start").is_none() && context.get("range_end").is_none());
    let usage = backend.call("chat.usage", json!({}));
    assert_eq!(usage["meeting_id"], id);
    assert_eq!(usage["retrieval_mode"], false);
    assert_eq!(usage["tool_tokens"], 0);
    assert_eq!(usage["compressed"], false);
    assert_eq!(usage["can_compress"], false);

    let unfinished = backend.response(
        "notes.from_chat",
        json!({"meeting_id":id,"request_id":"absent"}),
    );
    assert_eq!(unfinished["error"]["message"], "该回答尚未完成或不存在");
    assert_eq!(backend.call("notes.groups", json!({})), json!([]));

    let mut first_request = Value::Null;
    for index in 1..=3 {
        let request = backend.call(
            "chat.send",
            json!({
                "question": format!("何时验收？第 {index} 次，请检查。").repeat(10)
            }),
        );
        let reqid = request["request_id"].clone();
        if index == 1 {
            first_request = reqid.clone();
        }
        let finished = backend.event(|event| {
            event["name"] == "chat.updated"
                && event["payload"]["messages"]
                    .as_array()
                    .and_then(|messages| messages.last())
                    .is_some_and(|last| {
                        last["request_id"] == reqid && last["status"] == "completed"
                    })
        });
        let update = finished["payload"].as_object().unwrap();
        assert_eq!(
            update.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "meeting_id",
                "messages",
                "context",
                "activity",
                "activity_request_id"
            ]
        );
        assert_eq!(update["meeting_id"], id);
        let progress = backend.event(|event| {
            event["name"] == "chat.activity"
                && event["payload"]["request_id"] == reqid
                && event["payload"]["activity"]
                    .as_str()
                    .unwrap()
                    .contains("单次请求")
        });
        assert_eq!(progress["payload"].as_object().unwrap().len(), 3);
        let body = http.received();
        assert!(!body.to_string().contains(&record));
        assert!(body.to_string().contains("周五完成验收。"));
        let history = backend.call("chat.list", json!({}));
        assert_eq!(history["messages"][2 * index - 1]["request_id"], reqid);
        assert!(history["preview"].is_null());
    }
    assert_eq!(
        backend.call("snapshot", json!({}))["meeting"]["metadata"]["summary_cursor"],
        0
    );

    let started = backend.call("chat.compress", json!({"meeting_id":id}));
    let body = http.received();
    let user = body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    let request: Value = serde_json::from_str(user).unwrap();
    let older = request["older_chat_messages"].as_array().unwrap();
    assert_eq!(older.len(), 2);
    assert!(older[0]["text"].as_str().unwrap().contains("第 1 次"));
    let other = backend.call("meetings.open", json!({"directory":other}))["metadata"]["id"].clone();
    http.release_compression.send(()).unwrap();
    let compacted = backend.event(|event| {
        event["name"] == "chat.updated"
            && event["payload"]["meeting_id"] == id
            && event["payload"]["context"]["request_id"] == started["request_id"]
            && event["payload"]["context"]["status"] == "completed"
    });
    assert_eq!(compacted["payload"]["context"]["through_message"], 2);
    assert_eq!(backend.call("chat.list", json!({}))["meeting_id"], other);

    let note = backend.call(
        "notes.from_chat",
        json!({"meeting_id":id,"request_id":first_request}),
    );
    assert!(
        note["content"]
            .as_str()
            .unwrap()
            .starts_with("周五完成。[00:00:03]")
    );
    assert!(
        note["content"]
            .as_str()
            .unwrap()
            .contains("来源：[00:00:03–00:00:06]")
    );
    assert_eq!(backend.call("notes.groups", json!({}))[0]["meeting_id"], id);
    backend.call(
        "notes.update",
        json!({"note_id":note["id"],"title":"笔记新名","content":"整理后的文字"}),
    );
    let group = backend.call("notes.meeting_group", json!({"meeting_id":id}));
    assert_eq!(group["id"], note["group_id"]);
    assert_eq!(group["meeting_id"], id);
    let repeated = backend.call(
        "notes.from_chat",
        json!({"meeting_id":id,"request_id":first_request}),
    );
    assert_eq!(repeated["id"], note["id"]);
    assert_eq!(repeated["content"], "整理后的文字");

    backend.call("meetings.open", json!({"directory":directory}));
    let history = backend.call("chat.list", json!({}));
    assert_eq!(history["context"]["summary"], "已核对周五验收");
    assert_eq!(history["messages"].as_array().unwrap().len(), 6);
    let reset = backend.call("chat.context.reset", json!({"meeting_id":id}));
    assert_eq!(reset["through_message"], 0);
    assert_eq!(reset["summary"], "");
    assert_eq!(
        backend.call("chat.list", json!({}))["messages"],
        history["messages"]
    );
    assert_eq!(backend.call("chat.cancel", json!({})), false);

    // Use a small separate meeting so the deliberately large chat source is never a summary input.
    let summary_directory = meeting(&backend.root, "待总结会议", "小型会议原文。");
    backend.call("meetings.open", json!({"directory":summary_directory}));
    assert_eq!(backend.call("summary.request", json!({})), true);
    let body = http.received();
    assert!(body.to_string().contains("小型会议原文。"));
    assert_eq!(body["stream"], false);
    backend.event(|event| event["name"] == "summary.summary");
    let snapshot = backend.call("snapshot", json!({}));
    assert_eq!(snapshot["meeting"]["metadata"]["summary_cursor"], 1);
    assert_eq!(
        snapshot["meeting"]["summaries"][0]["text"],
        "## 讨论\n安排周五验收。"
    );
    assert_eq!(backend.call("meetings.export", json!({}))["success"], true);

    backend.call("meetings.open", json!({"directory":directory}));
    let deleted = backend.call("meetings.delete", json!({"directory":directory}));
    assert_eq!(deleted["id"], id);
    assert_eq!(deleted["current"], true);
    assert!(!directory.exists());
    assert!(backend.call("snapshot", json!({}))["meeting"].is_null());
    assert_eq!(
        backend.call("notes.list", json!({"group_id":note["group_id"]}))[0]["content"],
        "整理后的文字"
    );
    backend.call("notes.group.delete", json!({"group_id":note["group_id"]}));
    assert_eq!(backend.call("notes.groups", json!({})), json!([]));

    let group = backend.call("notes.group.create", json!({"title":"独立分组"}));
    backend.call(
        "notes.group.rename",
        json!({"group_id":group["id"],"title":"新名称"}),
    );
    assert_eq!(
        backend.call("notes.groups", json!({}))[0]["title"],
        "新名称"
    );
    let note = backend.call("notes.create", json!({"group_id":group["id"]}));
    assert_eq!(note["title"], "新笔记");
    backend.call("notes.delete", json!({"note_id":note["id"]}));
    assert_eq!(
        backend.call("notes.list", json!({"group_id":group["id"]})),
        json!([])
    );
    let actions: Vec<_> = backend
        .events
        .iter()
        .filter(|event| event["name"] == "notes.changed")
        .map(|event| event["payload"]["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "from_chat",
            "update",
            "meeting_group",
            "from_chat",
            "group.delete",
            "group.create",
            "group.rename",
            "create",
            "delete"
        ]
    );

    backend.call(
        "captions.configure",
        json!({"target_language":"en","api_profile_id":"fixture"}),
    );
    assert_eq!(
        backend.call("captions.watch", json!({"enabled":true})),
        true
    );
    assert_eq!(
        backend.call("captions.watch", json!({"enabled":false})),
        false
    );
    assert_eq!(
        backend.call("configuration.get", json!({}))["captions"]["target_language"],
        "en"
    );
    backend.shutdown();
}
