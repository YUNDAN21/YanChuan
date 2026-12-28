use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{Mutex as AsyncMutex, oneshot},
};

type Reply = Result<Value, String>;
type Pending = HashMap<u64, oneshot::Sender<Reply>>;

pub fn timeout_for(method: &str) -> Duration {
    Duration::from_secs(match method {
        "hello"
        | "shutdown"
        | "devices.list"
        | "models.list"
        | "profiles.models"
        | "profiles.agent_version"
        | "profiles.agent_catalog" => 120,
        "recordings.read" | "voiceprints.preview" | "voiceprints.add" => 300,
        _ => 60,
    })
}

type EventSink = Arc<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;
#[derive(Default)]
struct InboxState {
    queue: VecDeque<Value>,
    sequence: u64,
    subscribed: bool,
    delivery_failed: bool,
    hello: Option<Value>,
    connected: bool,
    sink: Option<EventSink>,
}
#[derive(Default)]
pub struct Inbox(Mutex<InboxState>);
impl Inbox {
    pub fn set_sink(&self, sink: EventSink) {
        self.0.lock().unwrap().sink = Some(sink);
    }
    fn deliver(state: &mut InboxState, mut value: Value) {
        state.sequence += 1;
        value["seq"] = json!(state.sequence);
        if state.subscribed {
            if let Some(sink) = &state.sink
                && sink(&value).is_ok()
            {
                return;
            }
            state.subscribed = false;
            state.delivery_failed = true;
        }
        if state.queue.len() >= 2048 {
            state.queue.pop_front();
        }
        state.queue.push_back(value);
    }
    pub fn push(&self, value: Value) {
        Self::deliver(&mut self.0.lock().unwrap(), value);
    }
    fn begin_connect(&self) {
        let mut state = self.0.lock().unwrap();
        state.hello = None;
        state.connected = false;
    }
    fn connected(&self, hello: Value) {
        let mut state = self.0.lock().unwrap();
        if state.delivery_failed {
            state.subscribed = true;
            state.delivery_failed = false;
            state.queue.clear();
        }
        state.hello = Some(hello.clone());
        state.connected = true;
        Self::deliver(&mut state, json!({"type":"connected", "hello":hello}));
    }
    // Pause delivery before sending hello. The reader can advance past the reply
    // before the request task wakes up, so publish the snapshot and replay under
    // the same lock, with new bridge sequence numbers.
    fn pause_delivery(&self) -> (bool, u64) {
        let mut state = self.0.lock().unwrap();
        let listening = state.subscribed || state.delivery_failed;
        state.subscribed = false;
        state.delivery_failed = false;
        state.queue.clear();
        (listening, state.sequence)
    }

    fn resume_delivery(&self, listening: bool, start: u64, hello: Option<&Value>) -> bool {
        let mut state = self.0.lock().unwrap();
        if hello.is_some() && state.connected && state.sequence - start > state.queue.len() as u64 {
            return false; // Overflow during hello. Take a newer snapshot.
        }
        let events = std::mem::take(&mut state.queue);
        state.subscribed = listening;
        let mut through = None;
        if let Some(value) = hello.filter(|_| state.connected) {
            through = value["snapshot"]["sequence"].as_u64();
            state.hello = Some(value.clone());
            Self::deliver(&mut state, json!({"type":"connected", "hello":value}));
        }
        for event in events {
            if let (Some(seq), Some(limit)) = (event["data"]["seq"].as_u64(), through)
                && seq <= limit
            {
                continue;
            }
            Self::deliver(&mut state, event);
        }
        true
    }

    pub fn disconnected(&self, message: &str) {
        let mut state = self.0.lock().unwrap();
        state.connected = false;
        state.hello = None;
        Self::deliver(
            &mut state,
            json!({"type":"disconnected", "message":message}),
        );
    }
    async fn refresh_snapshot(
        &self,
        hello: impl std::future::Future<Output = Reply>,
    ) -> Result<(), String> {
        // Queue events that arrive between installing the listener and taking the snapshot.
        {
            let mut state = self.0.lock().unwrap();
            state.subscribed = false;
            state.delivery_failed = false;
            state.queue.clear();
        }
        let fresh = hello.await;
        let mut state = self.0.lock().unwrap();
        match fresh {
            Ok(value) if state.connected => state.hello = Some(value),
            Err(error) => {
                state.delivery_failed = true;
                return Err(error);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn subscribe(&self) -> Value {
        let mut state = self.0.lock().unwrap();
        let events: Vec<Value> = state.queue.drain(..).collect();
        state.subscribed = true;
        state.delivery_failed = false;
        json!({"hello":state.hello, "connected":state.connected, "events":events})
    }
}

struct Connection {
    inbox: Arc<Inbox>,
    child: AsyncMutex<Child>,
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
    input: AsyncMutex<Option<ChildStdin>>,
    pending: Mutex<Pending>,
    next: AtomicU64,
    connected: AtomicBool,
    closing: AtomicBool,
    readers: AsyncMutex<Vec<tokio::task::JoinHandle<()>>>,
}
impl Connection {
    fn receive(&self, value: Value, inbox: &Inbox) {
        if !self.connected.load(Ordering::SeqCst) {
            return;
        }
        if value["type"] == "event" {
            // The bridge sequence survives reconnects; retain the backend sequence and
            // session identity separately so semantic projections keep their meaning.
            inbox.push(json!({"type":"event", "name":value["name"],
                "data":value}));
        } else if let Some(id) = value["id"].as_u64()
            && let Some(reply) = self.pending.lock().unwrap().remove(&id)
        {
            let result = if value.get("error").is_some() {
                Err(value["error"]["message"]
                    .as_str()
                    .unwrap_or("后端请求失败")
                    .to_owned())
            } else {
                Ok(value["result"].clone())
            };
            let _ = reply.send(result);
        }
    }
    fn disconnect(&self, inbox: &Inbox, message: &str) {
        let was_connected = {
            let mut pending = self.pending.lock().unwrap();
            let old = self.connected.swap(false, Ordering::SeqCst);
            for (_, reply) in pending.drain() {
                let _ = reply.send(Err(message.to_owned()));
            }
            old
        };
        if was_connected && !self.closing.load(Ordering::SeqCst) {
            inbox.disconnected(message);
        }
    }
    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Reply {
        let deadline = tokio::time::Instant::now() + timeout;
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut message = serde_json::to_vec(&json!({"id":id,"method":method,"params":params}))
            .map_err(|e| e.to_string())?;
        message.push(b'\n');
        let (send, receive) = oneshot::channel();
        {
            let mut input = tokio::time::timeout_at(deadline, self.input.lock())
                .await
                .map_err(|_| "后端排队超时，本次请求未发送。")?;
            if tokio::time::Instant::now() >= deadline {
                return Err("后端排队超时，本次请求未发送。".into());
            }
            let writer = input.as_mut().ok_or("后端已退出")?;
            {
                let mut pending = self.pending.lock().unwrap();
                if !self.connected.load(Ordering::SeqCst)
                    || (self.closing.load(Ordering::SeqCst)
                        && !matches!(method, "snapshot" | "session.stop" | "shutdown"))
                {
                    return Err("后端未连接或正在退出。".into());
                }
                pending.insert(id, send);
            }
            let written = tokio::time::timeout_at(deadline, async {
                writer.write_all(&message).await?;
                writer.flush().await
            })
            .await;
            if !matches!(written, Ok(Ok(()))) {
                // Never append a new JSON line to a possibly truncated frame.
                input.take();
                let error = "后端写入中断，结果待确认，请重新连接并核对记录。";
                self.disconnect(&self.inbox, error);
                return Err(error.into());
            }
        }
        let result = tokio::time::timeout_at(deadline, receive).await;
        self.pending.lock().unwrap().remove(&id);
        match result {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => Err("后端通信中断，请重新连接。".into()),
            Err(_) => {
                let message = format!(
                    "后端在 {} 秒内没有响应，结果待确认，请重新连接并核对记录。",
                    timeout.as_secs()
                );
                if self.connected.load(Ordering::SeqCst) {
                    self.inbox
                        .push(json!({"type":"timeout", "message":message}));
                }
                Err(message)
            }
        }
    }
    async fn end(&self, graceful: bool) -> Result<(), String> {
        self.end_with_timeouts(graceful, timeout_for("shutdown"), Duration::from_secs(60))
            .await
    }
    async fn end_with_timeouts(
        &self,
        graceful: bool,
        shutdown_timeout: Duration,
        grace: Duration,
    ) -> Result<(), String> {
        self.closing.store(true, Ordering::SeqCst);
        // Once a failed exit has been surfaced, a subsequent close should be
        // able to reap the already disconnected process.
        let confirm_shutdown = graceful && self.connected.load(Ordering::SeqCst);
        if confirm_shutdown {
            // The snapshot is ordered after previously submitted starts. Reject
            // new starts before taking it, including writes queued for stdin.
            let check = async {
                let snapshot = self.call("snapshot", json!({}), shutdown_timeout).await?;
                if snapshot["active"] == true {
                    // Only the explicit foreground action may stop an identified session.
                    // A queued start can race the UI's last idle snapshot.
                    return Err("任务仍在进行，请先结束任务或等待保存完成。".to_owned());
                }
                Ok(())
            }
            .await;
            if let Err(message) = check {
                self.closing.store(false, Ordering::SeqCst);
                return Err(message);
            }
            self.call("shutdown", json!({}), shutdown_timeout).await?;
        }
        self.input.lock().await.take();
        let mut child = self.child.lock().await;
        match tokio::time::timeout(grace, child.wait()).await {
            Ok(Ok(status)) if !confirm_shutdown || status.success() => {}
            Ok(Ok(_)) => return Err("后端异常退出，请检查已保存的会议记录。".into()),
            Ok(Err(_)) => return Err("无法确认后端退出状态，请稍后重试。".into()),
            Err(_) if graceful => return Err("后端仍在收尾，未强制结束，请稍后再退出。".into()),
            Err(_) => {
                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawHandle;
                    use windows::Win32::{
                        Foundation::HANDLE, System::JobObjects::TerminateJobObject,
                    };
                    if unsafe { TerminateJobObject(HANDLE(self.job.as_raw_handle()), 1) }.is_err() {
                        self.closing.store(false, Ordering::SeqCst);
                        return Err("无法结束后端进程树，请关闭后台进程后重试。".into());
                    }
                }
                #[cfg(not(windows))]
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        drop(child);
        // A descendant may keep a pipe open even after the child exited.
        let deadline = tokio::time::Instant::now() + grace;
        for mut reader in self.readers.lock().await.drain(..) {
            if tokio::time::timeout_at(deadline, &mut reader)
                .await
                .is_err()
            {
                reader.abort();
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn job_for(child: &Child) -> Result<std::os::windows::io::OwnedHandle, String> {
    use std::{
        mem::size_of_val,
        os::windows::io::{FromRawHandle, OwnedHandle},
        ptr,
    };
    use windows::{
        Win32::{
            Foundation::HANDLE,
            System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
        },
        core::PCWSTR,
    };

    let process = child.raw_handle().ok_or("无法取得后端进程句柄。")?;
    // Only this connection owns the job handle. Its descendants cannot inherit the handle.
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null())
            .map_err(|error| format!("无法创建后端进程组：{error}"))?;
        let owned = OwnedHandle::from_raw_handle(job.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )
        .and_then(|()| AssignProcessToJobObject(job, HANDLE(process)))
        .map_err(|error| format!("无法加入后端进程组：{error}"))?;
        Ok(owned)
    }
}

#[derive(Clone)]
pub struct Launch {
    pub backend: PathBuf,
    pub is_python: bool,
    pub root: PathBuf,
    pub data: PathBuf,
    pub native: Option<PathBuf>,
    pub pcm: Option<PathBuf>,
    #[cfg(test)]
    pub script: Option<PathBuf>,
}

pub fn backend_log_path(data: &Path) -> PathBuf {
    data.join("data/desktop-backend/stderr.log")
}

impl Launch {
    fn command(&self) -> Result<Command, String> {
        if !self.backend.is_file() {
            let message = if self.is_python {
                "请先运行启动脚本安装后端依赖。"
            } else {
                "找不到后端可执行文件。"
            };
            return Err(format!("{message}路径：{}", self.backend.display()));
        }
        let mut command = Command::new(&self.backend);
        if self.is_python {
            command.arg("-u");
            #[cfg(test)]
            let script = self.script.as_ref();
            #[cfg(not(test))]
            let script: Option<&PathBuf> = None;
            if let Some(script) = script {
                command.arg(script);
            } else {
                command.args(["-m", "livecaptions_backend"]);
            }
            command
                .env("PYTHONUTF8", "1")
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env_remove("PYTHONHOME")
                .env_remove("PYTHONPATH");
        }
        command.arg("--root").arg(&self.data);
        if let Some(pcm) = &self.pcm {
            command.arg("--verify-pcm").arg(pcm);
        }
        if let Some(native) = &self.native {
            command.arg("--native-library").arg(native);
        }
        command
            .current_dir(&self.root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        Ok(command)
    }
}

fn open_stderr_log(log: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(log.parent().unwrap())?;
    if std::fs::metadata(log).is_ok_and(|metadata| metadata.len() > 5 * 1024 * 1024) {
        let _ = std::fs::rename(log, log.with_extension("log.1"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
}

pub struct Bridge {
    pub inbox: Arc<Inbox>,
    launch: Launch,
    active: AsyncMutex<Option<Arc<Connection>>>,
    lifecycle: AsyncMutex<()>,
}
impl Bridge {
    pub fn new(launch: Launch) -> Self {
        Self {
            inbox: Arc::new(Inbox::default()),
            launch,
            active: AsyncMutex::new(None),
            lifecycle: AsyncMutex::new(()),
        }
    }
    pub async fn connect(&self, reconnect: bool) -> Result<(Value, bool), String> {
        let _guard = if reconnect {
            self.lifecycle
                .try_lock()
                .map_err(|_| "正在连接或退出，请稍候。")?
        } else {
            self.lifecycle.lock().await
        };
        let old = self.active.lock().await.clone();
        if let Some(old) = old {
            if !reconnect && old.connected.load(Ordering::SeqCst) {
                return self
                    .inbox
                    .0
                    .lock()
                    .unwrap()
                    .hello
                    .clone()
                    .map(|hello| (hello, false))
                    .ok_or("后端握手尚未完成".into());
            }
            if old.connected.load(Ordering::SeqCst) {
                // A response timeout does not invalidate framing. Refresh authoritative
                // state on this connection without interrupting a live session.
                let (listening, mut start) = self.inbox.pause_delivery();
                loop {
                    let reply = old.call("hello", json!({}), Duration::from_secs(5)).await;
                    if !self
                        .inbox
                        .resume_delivery(listening, start, reply.as_ref().ok())
                    {
                        start = self.inbox.pause_delivery().1;
                        continue;
                    }
                    if !old.connected.load(Ordering::SeqCst) {
                        return Err("后端已断开，请重新连接。".into());
                    }
                    if let Ok(hello) = reply {
                        return Ok((hello, true));
                    }
                    // Require another explicit reconnect before replacing a live process.
                    let message = "无法确认后端状态。再次连接将重启后端，未保存的转写可能丢失。";
                    old.disconnect(&self.inbox, message);
                    return Err(message.into());
                }
            }
            self.inbox.begin_connect();
            old.end(false).await?;
        }
        *self.active.lock().await = None;
        self.inbox.begin_connect();
        let result = self.start().await;
        if let Err(message) = &result {
            let connection = self.active.lock().await.clone();
            if let Some(connection) = connection {
                connection.disconnect(&self.inbox, message);
                connection.end(false).await?;
                self.active.lock().await.take();
            } else {
                self.inbox.disconnected(message);
            }
        }
        result.map(|hello| (hello, true))
    }
    async fn start(&self) -> Reply {
        let mut child = self
            .launch
            .command()?
            .spawn()
            .map_err(|e| format!("无法启动后端进程：{e}"))?;
        #[cfg(windows)]
        let job = job_for(&child)?;
        let output = child.stdout.take().unwrap();
        let errors = child.stderr.take().unwrap();
        let connection = Arc::new(Connection {
            inbox: self.inbox.clone(),
            input: AsyncMutex::new(child.stdin.take()),
            child: AsyncMutex::new(child),
            #[cfg(windows)]
            job,
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            connected: AtomicBool::new(true),
            closing: AtomicBool::new(false),
            readers: AsyncMutex::new(Vec::new()),
        });
        *self.active.lock().await = Some(connection.clone());
        let reader = connection.clone();
        let inbox = self.inbox.clone();
        let output_reader = tokio::spawn(async move {
            let mut lines = BufReader::new(output).lines();
            let mut reason = "后端已退出，已保存的会议记录可重新打开。";
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => match serde_json::from_str(&line) {
                        Ok(value) => reader.receive(value, &inbox),
                        Err(_) => {
                            reason = "后端通信中断，请重新连接。";
                            break;
                        }
                    },
                    Ok(None) => break,
                    Err(_) => {
                        reason = "后端通信中断，请重新连接。";
                        break;
                    }
                }
            }
            reader.disconnect(&inbox, reason);
        });
        let log = backend_log_path(&self.launch.data);
        let error_reader = tokio::spawn(async move {
            let mut file = open_stderr_log(&log).ok();
            let mut lines = BufReader::new(errors).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(file) = file.as_mut() {
                    use std::io::Write;
                    let _ = writeln!(file, "{line}");
                }
            }
        });
        connection
            .readers
            .lock()
            .await
            .extend([output_reader, error_reader]);
        let hello = connection
            .call("hello", json!({}), timeout_for("hello"))
            .await?;
        if hello["protocol"] != 1 {
            return Err("后端协议版本不匹配".into());
        }
        {
            let _gate = connection.pending.lock().unwrap();
            if !connection.connected.load(Ordering::SeqCst) {
                return Err("后端已退出，已保存的会议记录可重新打开。".into());
            }
            self.inbox.connected(hello.clone());
        }
        Ok(hello)
    }
    pub async fn subscribe(&self) -> Reply {
        let _guard = self.lifecycle.lock().await;
        let active = self.active.lock().await.clone();
        if let Some(connection) = active.filter(|c| c.connected.load(Ordering::SeqCst)) {
            self.inbox
                .refresh_snapshot(connection.call("hello", json!({}), timeout_for("hello")))
                .await?;
        }
        Ok(self.inbox.subscribe())
    }
    pub async fn call(&self, method: &str, params: Value) -> Reply {
        let connection = self
            .active
            .lock()
            .await
            .clone()
            .ok_or("后端未连接，请重新连接。")?;
        connection.call(method, params, timeout_for(method)).await
    }
    pub async fn backend_exited(&self) -> bool {
        let active = self.active.lock().await;
        match active.as_ref() {
            None => true,
            Some(connection) => matches!(connection.child.lock().await.try_wait(), Ok(Some(_))),
        }
    }

    pub async fn close(&self) -> Result<(), String> {
        let _guard = self.lifecycle.lock().await;
        let connection = self.active.lock().await.clone();
        if let Some(connection) = connection {
            if let Err(message) = connection.end(true).await {
                if connection.closing.load(Ordering::SeqCst)
                    || !connection.connected.load(Ordering::SeqCst)
                {
                    connection.disconnect(&self.inbox, &message);
                    self.inbox.disconnected(&message);
                }
                return Err(message);
            }
        }
        self.active.lock().await.take();
        self.inbox.begin_connect();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn launch() -> Launch {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        Launch {
            backend: root.join("apps/desktop-backend/.venv/Scripts/python.exe"),
            is_python: true,
            data: crate::test_data_dir(),
            native: None,
            pcm: None,
            script: Some(root.join("apps/desktop-tauri/tests/fake_backend.py")),
            root,
        }
    }
    fn collect(inbox: &Inbox) -> Arc<Mutex<Vec<Value>>> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let target = events.clone();
        inbox.set_sink(Arc::new(move |value| {
            target.lock().unwrap().push(value.clone());
            Ok(())
        }));
        events
    }
    #[tokio::test]
    async fn framing_concurrent_requests_errors_and_graceful_exit() {
        let launch = launch();
        let data = launch.data.clone();
        let bridge = Bridge::new(launch);
        let (hello, fresh) = bridge.connect(false).await.unwrap();
        assert!(fresh);
        assert_eq!(hello["protocol"], 1);
        let subscription = bridge.inbox.subscribe();
        assert_eq!(subscription["connected"], true);
        assert_eq!(
            subscription["events"][0]["data"]["payload"]["text"],
            "订阅前\n第二行"
        );
        assert_eq!(subscription["events"][0]["data"]["session_id"], "fixture");
        assert_eq!(subscription["events"][1]["type"], "connected");
        let (a, b) = tokio::join!(
            bridge.call("delayed", json!({"text":"中文\n第二行"})),
            bridge.call("echo", json!({"value":2}))
        );
        assert_eq!(a.unwrap()["text"], "中文\n第二行");
        assert_eq!(b.unwrap()["value"], 2);
        assert_eq!(
            bridge.call("fail", json!({})).await.unwrap_err(),
            "测试请求失败"
        );
        bridge.close().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("graceful.txt")).unwrap(),
            "closed"
        );
        assert!(
            std::fs::read_to_string(data.join("data/desktop-backend/stderr.log"))
                .unwrap()
                .contains("fixture started")
        );
    }
    #[tokio::test]
    async fn timeout_removes_request_and_discards_late_reply() {
        let bridge = Bridge::new(launch());
        bridge.connect(false).await.unwrap();
        let active = bridge.active.lock().await.clone().unwrap();
        assert!(
            active
                .call("delayed", json!({"late":true}), Duration::from_millis(5))
                .await
                .unwrap_err()
                .contains("没有响应")
        );
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(active.pending.lock().unwrap().is_empty());
        assert_eq!(
            bridge.call("echo", json!({"ok":true})).await.unwrap()["ok"],
            true
        );
        bridge.close().await.unwrap();
    }
    #[tokio::test]
    async fn disconnection_cached_and_reconnect_pushed_once() {
        let bridge = Bridge::new(launch());
        let pushed = collect(&bridge.inbox);
        assert!(bridge.connect(false).await.unwrap().1);
        assert!(!bridge.connect(false).await.unwrap().1);
        assert!(bridge.call("die", json!({})).await.is_err());
        let subscription = bridge.inbox.subscribe();
        assert_eq!(subscription["connected"], false);
        assert!(subscription["hello"].is_null());
        let events = subscription["events"].as_array().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e["type"] == "disconnected")
                .count(),
            1
        );
        assert_eq!(
            events.iter().filter(|e| e["type"] == "connected").count(),
            1
        );
        let last = events.last().unwrap()["seq"].as_u64().unwrap();
        assert!(bridge.connect(true).await.unwrap().1);
        bridge.call("emit", json!({"count":50})).await.unwrap();
        let events = pushed.lock().unwrap().clone();
        assert_eq!(events.len(), 52); // early + connected + 50 ticks
        assert_eq!(events[0]["seq"], last + 1);
        assert_eq!(events[1]["type"], "connected");
        for pair in events.windows(2) {
            assert_eq!(pair[0]["seq"].as_u64().unwrap() + 1, pair[1]["seq"]);
        }
        assert!(
            bridge.inbox.subscribe()["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        bridge.close().await.unwrap();
        assert!(
            !pushed
                .lock()
                .unwrap()
                .iter()
                .any(|e| e["type"] == "disconnected")
        );
    }
    #[test]
    fn subscription_boundary_has_no_loss_or_duplicates() {
        let inbox = Arc::new(Inbox::default());
        let pushed = collect(&inbox);
        for i in 0..50 {
            inbox.push(json!({"index":i}));
        }
        let producer = inbox.clone();
        let worker = std::thread::spawn(move || {
            for i in 50..1000 {
                producer.push(json!({"index":i}));
            }
        });
        let subscription = inbox.subscribe();
        worker.join().unwrap();
        let mut events = subscription["events"].as_array().unwrap().clone();
        events.extend(pushed.lock().unwrap().clone());
        assert_eq!(events.len(), 1000);
        for (index, event) in events.iter().enumerate() {
            assert_eq!(event["index"], index);
            assert_eq!(event["seq"], index + 1);
        }
        assert!(inbox.subscribe()["events"].as_array().unwrap().is_empty());
    }
    #[test]
    fn resubscribe_refreshes_recording_and_preserves_events_during_hello() {
        let inbox = Inbox::default();
        inbox.connected(json!({"snapshot":{"active":false}}));
        inbox.subscribe();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(inbox.refresh_snapshot(async {
                inbox.push(json!({"name":"transcript","data":{"seq":6,"session_id":"A"}}));
                Ok(json!({"snapshot":{"active":true,"session_id":"A","sequence":5}}))
            }))
            .unwrap();
        let next = inbox.subscribe();
        assert_eq!(next["hello"]["snapshot"]["active"], true);
        assert_eq!(next["hello"]["snapshot"]["session_id"], "A");
        assert_eq!(next["events"][0]["data"]["seq"], 6);
        assert!(inbox.subscribe()["events"].as_array().unwrap().is_empty());
    }

    #[test]
    fn reconnect_after_delivery_failure_restores_current_session() {
        let inbox = Inbox::default();
        inbox.connected(json!({"snapshot":{"active":false}}));
        inbox.subscribe();
        inbox.set_sink(Arc::new(|_| Err("window unavailable".into())));
        for i in 0..3000 {
            inbox.push(json!({"index":i}));
        }
        assert_eq!(inbox.0.lock().unwrap().queue.len(), 2048);
        let delivered = Arc::new(Mutex::new(vec![]));
        let observed = delivered.clone();
        inbox.set_sink(Arc::new(move |v| {
            observed.lock().unwrap().push(v.clone());
            Ok(())
        }));
        inbox.connected(json!({"snapshot":{"active":true,"session_id":"A"}}));
        inbox.push(json!({"name":"transcript"}));
        let messages = delivered.lock().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["hello"]["snapshot"]["session_id"], "A");
        assert_eq!(messages[1]["name"], "transcript");
        assert!(inbox.subscribe()["events"].as_array().unwrap().is_empty());
    }

    #[test]
    fn hot_reconnect_orders_snapshot_before_newer_events() {
        for failed in [false, true] {
            let inbox = Inbox::default();
            inbox.connected(json!({"snapshot":{"sequence":1}}));
            inbox.subscribe();
            if failed {
                inbox.set_sink(Arc::new(|_| Err("lost".into())));
                inbox.push(json!({"data":{"seq":2}}));
            }
            let delivered = Arc::new(Mutex::new(vec![]));
            let observed = delivered.clone();
            inbox.set_sink(Arc::new(move |v| {
                observed.lock().unwrap().push(v.clone());
                Ok(())
            }));
            let (listening, start) = inbox.pause_delivery();
            for (name, seq) in [("state", 50), ("transcript", 51), ("finished", 52)] {
                inbox.push(json!({"type":"event","name":name,"data":{"seq":seq}}));
            }
            assert!(delivered.lock().unwrap().is_empty());
            let hello = json!({"snapshot":{"sequence":50}});
            assert!(inbox.resume_delivery(listening, start, Some(&hello)));
            let values = delivered.lock().unwrap();
            assert_eq!(values.len(), 3);
            assert_eq!(values[0]["type"], "connected");
            assert_eq!(values[1]["name"], "transcript");
            assert_eq!(values[2]["name"], "finished");
            assert!(
                values
                    .windows(2)
                    .all(|w| w[0]["seq"].as_u64() < w[1]["seq"].as_u64())
            );
            drop(values);
            let (_, start) = inbox.pause_delivery();
            for _ in 0..2049 {
                inbox.push(json!({}));
            }
            assert!(!inbox.resume_delivery(true, start, Some(&hello)));
        }
    }

    #[test]
    fn failed_push_remains_available_to_next_subscription() {
        let inbox = Inbox::default();
        inbox.set_sink(Arc::new(|_| Err("window unavailable".into())));
        inbox.subscribe();
        inbox.push(json!({"name":"retained"}));
        assert_eq!(inbox.subscribe()["events"][0]["name"], "retained");
    }
    #[cfg(windows)]
    fn alive(pid: u32) -> bool {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
            fn GetExitCodeProcess(process: *mut std::ffi::c_void, code: *mut u32) -> i32;
            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        }
        unsafe {
            let handle = OpenProcess(0x1000, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0;
            let success = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            success != 0 && code == 259
        }
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn failed_connection_cleanup_kills_entire_process_tree() {
        let bridge = Bridge::new(launch());
        bridge.connect(false).await.unwrap();
        let descendant = bridge.call("hang_on_shutdown", json!({})).await.unwrap()["child_pid"]
            .as_u64()
            .unwrap() as u32;
        let active = bridge.active.lock().await.clone().unwrap();
        let pid = active.child.lock().await.id().unwrap();
        assert!(alive(descendant));
        assert!(
            active
                .end_with_timeouts(true, Duration::from_millis(50), Duration::from_millis(100))
                .await
                .is_err()
        );
        assert!(alive(pid) && alive(descendant));
        active
            .end_with_timeouts(false, Duration::from_millis(50), Duration::from_millis(100))
            .await
            .unwrap();
        assert!(!alive(pid));
        assert!(!alive(descendant));
        bridge.close().await.unwrap();
    }
    #[test]
    fn timeout_table_matches_winui() {
        for name in [
            "hello",
            "shutdown",
            "devices.list",
            "models.list",
            "profiles.models",
            "profiles.agent_version",
            "profiles.agent_catalog",
        ] {
            assert_eq!(timeout_for(name).as_secs(), 120);
        }
        for name in [
            "snapshot",
            "session.start",
            "session.stop",
            "meetings.list",
            "subtitle.split",
        ] {
            assert_eq!(timeout_for(name).as_secs(), 60);
        }
    }
    #[test]
    fn launch_arguments_and_environment_are_specific_to_each_backend() {
        let mut launch = launch();
        launch.script = None;
        launch.backend = launch.data.join("pythonw.exe");
        std::fs::write(&launch.backend, "").unwrap();
        let command = launch.command().unwrap();
        let command = command.as_std();
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "-u",
                "-m",
                "livecaptions_backend",
                "--root",
                launch.data.to_str().unwrap()
            ]
        );
        let env: HashMap<_, _> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_str().unwrap(),
                    value.map(|value| value.to_str().unwrap()),
                )
            })
            .collect();
        assert_eq!(
            env,
            HashMap::from([
                ("PYTHONUTF8", Some("1")),
                ("PYTHONDONTWRITEBYTECODE", Some("1")),
                ("PYTHONHOME", None),
                ("PYTHONPATH", None)
            ])
        );

        launch.is_python = false;
        launch.backend = launch.data.join("yanchuan-backend.exe");
        std::fs::write(&launch.backend, "").unwrap();
        launch.pcm = Some(PathBuf::from("fixture.wav"));
        launch.native = Some(PathBuf::from("crispasr.dll"));
        let command = launch.command().unwrap();
        let command = command.as_std();
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "--root",
                launch.data.to_str().unwrap(),
                "--verify-pcm",
                "fixture.wav",
                "--native-library",
                "crispasr.dll"
            ]
        );
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn missing_executable_errors_distinguish_rust_and_python() {
        let mut launch = launch();
        launch.backend = launch.data.join("missing.exe");
        let error = launch.command().unwrap_err();
        assert_eq!(
            error,
            format!(
                "请先运行启动脚本安装后端依赖。路径：{}",
                launch.backend.display()
            )
        );
        launch.is_python = false;
        let error = launch.command().unwrap_err();
        assert_eq!(
            error,
            format!("找不到后端可执行文件。路径：{}", launch.backend.display())
        );
    }

    #[test]
    fn stderr_rotates_only_when_over_five_mib() {
        let current = backend_log_path(&crate::test_data_dir());
        let limit = 5 * 1024 * 1024;
        drop(open_stderr_log(&current).unwrap());
        std::fs::File::create(&current)
            .unwrap()
            .set_len(limit)
            .unwrap();
        assert_eq!(
            open_stderr_log(&current).unwrap().metadata().unwrap().len(),
            limit
        );
        let previous = current.with_extension("log.1");
        assert!(!previous.exists());
        std::fs::write(&previous, "old generation").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&current)
            .unwrap()
            .set_len(limit + 1)
            .unwrap();
        assert_eq!(
            open_stderr_log(&current).unwrap().metadata().unwrap().len(),
            0
        );
        assert_eq!(std::fs::metadata(previous).unwrap().len(), limit + 1);
    }
}
