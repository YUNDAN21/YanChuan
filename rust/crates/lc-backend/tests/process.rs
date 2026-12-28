use std::io::{self, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use lc_backend::{Router, serve};
use lc_meetings::store::{MeetingListItem, MeetingMetadata, TranscriptEntry};
use lc_service::{
    AppearanceSettings, AudioSourceState, CaptionEntry, CaptionSettings, Configuration,
    ConfigureChat, DeletedMeeting, DeviceDto, EventObserver, ExportStatus, MeetingContent,
    MeetingData, MeetingSettings, ModelDownload, ModelInventory, ModelSettings, QueryApiModels,
    RecordingRetentionPreview, Result, ServiceError, ServiceFacade, Snapshot, StartSession,
    StartedSession,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(3);
const EXPORT_WARNING: &str =
    "会议内容已保存，导出文件写入失败；请检查目录权限或磁盘空间后重试导出。";
const CONFIGURED_MARKER: &str = "fixture-configured";
const DRAFT_MARKER: &str = "fixture-draft";

#[derive(Default)]
struct State {
    sequence: i64,
    session_id: Option<String>,
    active: bool,
    source: Option<String>,
    requested_source: Option<String>,
    meeting: Option<MeetingData>,
    settings: MeetingSettings,
    appearance: Option<String>,
    recording: bool,
    preview: bool,
    export_fails: bool,
    closed: bool,
    stops: Vec<bool>,
    caption: Option<CaptionEntry>,
}

struct Mock {
    observer: Arc<EventObserver>,
    state: Mutex<State>,
}

impl Mock {
    fn new(observer: Arc<EventObserver>) -> Self {
        Self {
            observer,
            state: Mutex::new(State::default()),
        }
    }

    fn emit(&self, state: &mut State, name: &str, payload: Value) {
        lc_service::events::publish_locked(
            Some(&*self.observer),
            &mut state.sequence,
            state.session_id.as_deref(),
            name,
            payload,
        );
    }

    fn meeting(title: &str, directory: &Path, repetitions: usize) -> MeetingData {
        MeetingData {
            directory: directory.into(),
            metadata: MeetingMetadata {
                id: "fixture-id".into(),
                title: title.into(),
                started_at: "2026-12-10T00:00:00+00:00".into(),
                ended_at: None,
                status: "recording".into(),
                summary_cursor: 0,
                file_progress: None,
            },
            speakers: None,
            edits: None,
            entries: vec![TranscriptEntry {
                id: 1,
                source_key: "fixture".into(),
                start_seconds: 3.0,
                end_seconds: 6.0,
                text: "周五完成验收。".repeat(repetitions),
            }],
            summaries: Vec::new(),
            summary_errors: Vec::new(),
            export_error: String::new(),
            recording_path: None,
        }
    }

    fn source(state: &State) -> AudioSourceState {
        AudioSourceState {
            source: state.source.as_deref().unwrap_or("both").into(),
            requested_source: state.requested_source.clone(),
            switching: state.requested_source.is_some(),
        }
    }

    fn complete_source(&self) {
        let mut state = self.state.lock();
        state.source = state.requested_source.take();
        let completed =
            json!({"source":state.source,"requested_source":null,"switching":false,"error":""});
        self.emit(&mut state, "session.source", completed);
    }
}

impl ServiceFacade for Mock {
    fn configuration(&self) -> Result<Configuration> {
        let state = self.state.lock();
        let mut meeting = state.settings.clone();
        meeting.api_key = Some(CONFIGURED_MARKER.into());
        Ok(meeting.configuration(
            &AppearanceSettings {
                mode: state.appearance.clone().unwrap_or_else(|| "light".into()),
                close_to_tray: false,
            },
            &CaptionSettings::default(),
            PathBuf::from("fixtures/meetings"),
        ))
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let state = self.state.lock();
        let status = if state.active {
            "recording"
        } else if state.session_id.is_some() {
            "ended"
        } else {
            "idle"
        };
        Ok(Snapshot {
            sequence: state.sequence,
            session_id: state.session_id.clone(),
            state: status.into(),
            mode: if state.session_id.is_some() {
                "meeting"
            } else {
                "idle"
            }
            .into(),
            active: state.active,
            audio_source: Self::source(&state),
            summary_busy: false,
            summary_state: String::new(),
            meeting: state.meeting.clone(),
            captions: Vec::new(),
            pending: state.caption.clone(),
            translation_units: Vec::new(),
            translations: Vec::new(),
            translation_state: String::new(),
        })
    }

    fn set_appearance(&self, mode: &str) -> Result<()> {
        let mut state = self.state.lock();
        state.appearance = Some(mode.into());
        self.emit(&mut state, "appearance", json!(mode));
        Ok(())
    }

    fn configure_chat(&self, request: ConfigureChat) -> Result<()> {
        let mut state = self.state.lock();
        state.settings = state.settings.with_chat(request)?;
        Ok(())
    }

    fn start(&self, request: StartSession) -> Result<StartedSession> {
        let mut state = self.state.lock();
        let id = "session-fixture".to_owned();
        state.session_id = Some(id.clone());
        state.source = Some(request.selection.source);
        state.active = true;
        state.meeting = Some(Self::meeting(&request.title, Path::new("fixtures/会议"), 1));
        self.emit(
            &mut state,
            "state",
            json!({"state":"recording","mode":"meeting","active":true}),
        );
        Ok(StartedSession { session_id: id })
    }

    fn set_source(&self, source: &str, session_id: Option<&str>) -> Result<AudioSourceState> {
        let mut state = self.state.lock();
        if session_id.is_some() && session_id != state.session_id.as_deref() {
            return Err(ServiceError::request_failed("会议已切换，请重新选择音源"));
        }
        if !state.active {
            return Err(ServiceError::request_failed("只能在会议录音过程中切换音源"));
        }
        state.requested_source = Some(source.into());
        let switching = Self::source(&state);
        self.emit(&mut state, "session.source", json!(switching));
        Ok(switching)
    }

    fn stop(&self, cancel: bool) -> Result<()> {
        let mut state = self.state.lock();
        state.stops.push(cancel);
        if state.active {
            state.active = false;
            self.emit(&mut state, "finished", Value::Null);
        }
        Ok(())
    }

    fn close(&self) -> Result<()> {
        self.state.lock().closed = true;
        Ok(())
    }

    fn open_meeting(&self, directory: &Path) -> Result<MeetingData> {
        let mut state = self.state.lock();
        let meeting = Self::meeting("原会议", directory, 2000);
        state.meeting = Some(meeting.clone());
        self.emit(
            &mut state,
            "meeting.loaded",
            serde_json::to_value(&meeting).unwrap(),
        );
        Ok(meeting)
    }

    fn rename_meeting(&self, title: &str) -> Result<MeetingMetadata> {
        let mut state = self.state.lock();
        let meeting = state.meeting.as_mut().unwrap();
        meeting.metadata.title = title.into();
        let metadata = meeting.metadata.clone();
        self.emit(
            &mut state,
            "meeting.renamed",
            serde_json::to_value(&metadata).unwrap(),
        );
        Ok(metadata)
    }

    fn meeting_content(&self, kind: &str) -> Result<MeetingContent> {
        assert_eq!(kind, "all");
        Ok(MeetingContent {
            text: self.state.lock().meeting.as_ref().unwrap().entries[0]
                .text
                .clone(),
        })
    }

    fn delete_meeting(&self, directory: &Path) -> Result<DeletedMeeting> {
        let mut state = self.state.lock();
        let meeting = state.meeting.take().unwrap();
        assert_eq!(meeting.directory, directory);
        let deleted = DeletedMeeting {
            title: meeting.metadata.title,
            id: meeting.metadata.id,
            directory: directory.into(),
            current: true,
        };
        self.emit(
            &mut state,
            "meeting.deleted",
            serde_json::to_value(&deleted).unwrap(),
        );
        Ok(deleted)
    }

    fn list_meetings(&self) -> Result<Vec<MeetingListItem>> {
        assert!(self.state.lock().meeting.is_none());
        Ok(Vec::new())
    }

    fn export_meeting(&self) -> Result<ExportStatus> {
        let mut state = self.state.lock();
        let success = !state.export_fails;
        let error = if success { "" } else { EXPORT_WARNING };
        state.meeting.as_mut().unwrap().export_error = error.into();
        self.emit(&mut state, "summary.export", json!(error));
        Ok(ExportStatus {
            success,
            error: error.into(),
        })
    }

    fn preview_recording_retention(
        &self,
        mode: &str,
        count: i64,
    ) -> Result<RecordingRetentionPreview> {
        assert_eq!((mode, count), ("none", 10));
        let mut state = self.state.lock();
        assert!(state.recording);
        state.preview = true;
        Ok(RecordingRetentionPreview {
            token: "fixture-token".into(),
            deletion_count: 1,
            total_bytes: 364,
        })
    }

    fn configure_recording_retention(
        &self,
        mode: &str,
        count: i64,
        confirmation: Option<&str>,
    ) -> Result<Configuration> {
        assert_eq!((mode, count), ("none", 10));
        {
            let mut state = self.state.lock();
            if !state.preview || confirmation != Some("fixture-token") {
                return Err(ServiceError::request_failed(
                    "录音清理范围已变化，请重新预览并确认删除",
                ));
            }
            state.recording = false;
        }
        self.configuration()
    }

    fn redact(&self, message: &str) -> String {
        message.replace(CONFIGURED_MARKER, "[redacted]")
    }
}

struct PipeInput {
    pending: Cursor<Vec<u8>>,
    messages: Receiver<Vec<u8>>,
}

impl Read for PipeInput {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.pending.position() == self.pending.get_ref().len() as u64 {
            let Ok(bytes) = self.messages.recv() else {
                return Ok(0);
            };
            self.pending = Cursor::new(bytes);
        }
        self.pending.read(buffer)
    }
}

struct PipeOutput(Sender<Vec<u8>>);

impl Write for PipeOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .send(bytes.to_vec())
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Harness {
    input: Option<Sender<Vec<u8>>>,
    output: Receiver<Vec<u8>>,
    done: Receiver<Result<()>>,
    events: Vec<Value>,
}

impl Harness {
    fn start(
        factory: impl FnOnce(Arc<EventObserver>) -> Arc<dyn ServiceFacade> + Send + 'static,
    ) -> Self {
        let (input, messages) = unbounded();
        let (output, read) = unbounded();
        let (finish, done) = bounded(1);
        thread::spawn(move || {
            let result = serve(
                BufReader::new(PipeInput {
                    pending: Cursor::default(),
                    messages,
                }),
                PipeOutput(output),
                |observer| Ok(factory(observer)),
            );
            let _ = finish.send(result);
        });
        Self {
            input: Some(input),
            output: read,
            done,
            events: Vec::new(),
        }
    }

    fn send(&self, id: i64, method: &str, params: Value) {
        self.raw(&format!(
            "{}\n",
            json!({"id": id, "method": method, "params": params})
        ));
    }

    fn raw(&self, line: &str) {
        self.input
            .as_ref()
            .unwrap()
            .send(line.as_bytes().to_vec())
            .unwrap();
    }

    fn read(&self) -> Value {
        let bytes = self.output.recv_timeout(TIMEOUT).expect("missing response");
        serde_json::from_slice(&bytes).expect("invalid response")
    }

    fn response(&mut self, id: i64) -> Value {
        loop {
            let item = self.read();
            if item["type"] == "event" {
                self.events.push(item);
            } else {
                assert_eq!(item["id"], id);
                return item;
            }
        }
    }

    fn call(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(id, method, params);
        self.response(id)
    }

    fn finish(&self) {
        self.done
            .recv_timeout(TIMEOUT)
            .expect("transport did not exit")
            .unwrap();
    }

    fn mock() -> (Self, Arc<Mock>) {
        let (send, receive) = bounded(1);
        let harness = Self::start(move |observer| {
            let service = Arc::new(Mock::new(observer));
            send.send(service.clone()).unwrap();
            service
        });
        (harness, receive.recv_timeout(TIMEOUT).unwrap())
    }
}

#[test]
fn addressed_controls_bypass_export_but_other_commands_stay_serial() {
    struct SlowExport {
        entered: Sender<&'static str>,
        release: Receiver<()>,
    }

    impl ServiceFacade for SlowExport {
        fn export_meeting(&self) -> Result<ExportStatus> {
            self.entered.send("export").unwrap();
            self.release.recv_timeout(TIMEOUT).unwrap();
            Ok(ExportStatus {
                success: true,
                error: String::new(),
            })
        }

        fn chat_cancel_request(&self, meeting: &str, request: &str) -> Result<bool> {
            assert_eq!((meeting, request), ("A", "answer"));
            self.entered.send("cancel").unwrap();
            Ok(true)
        }

        fn stop_session(&self, session: &str, cancel: bool) -> Result<()> {
            assert_eq!(session, "one");
            assert!(!cancel);
            self.entered.send("stop").unwrap();
            Ok(())
        }

        fn list_meetings(&self) -> Result<Vec<MeetingListItem>> {
            self.entered.send("list").unwrap();
            Ok(Vec::new())
        }

        fn close(&self) -> Result<()> {
            Ok(())
        }
        fn redact(&self, text: &str) -> String {
            text.to_owned()
        }
    }

    let (entered, events) = unbounded();
    let (resume, release) = bounded(1);
    let mut h = Harness::start(move |_| Arc::new(SlowExport { entered, release }));
    h.send(1, "meetings.export", json!({}));
    assert_eq!(events.recv_timeout(TIMEOUT).unwrap(), "export");
    h.send(2, "meetings.list", json!({}));
    h.send(
        3,
        "chat.cancel",
        json!({"meeting_id":"A","request_id":"answer"}),
    );
    h.send(4, "session.stop", json!({"session_id":"one"}));
    let mut seen = [
        events.recv_timeout(TIMEOUT).unwrap(),
        events.recv_timeout(TIMEOUT).unwrap(),
    ];
    seen.sort();
    assert_eq!(seen, ["cancel", "stop"]);
    let responses = [h.read(), h.read()];
    assert!(responses.iter().all(|r| r["result"] == true));
    assert!(events.is_empty());
    resume.send(()).unwrap();
    assert_eq!(h.response(1)["result"]["success"], true);
    assert_eq!(h.response(2)["result"], json!([]));
    assert_eq!(h.call(5, "shutdown", json!({}))["result"]["closed"], true);
    h.finish();
}

#[test]
fn test_eof_closes_library_and_invalid_input_survives() {
    let (mut harness, service) = Harness::mock();
    for invalid in [
        "invalid\n",
        "[]\n",
        "{\"id\":3,\"method\":\"snapshot\",\"params\":null}\n",
    ] {
        harness.raw(invalid);
        assert_eq!(
            harness.read(),
            json!({"type":"response","id":null,"error":{"code":"invalid_request","message":"无效请求"}})
        );
    }
    for id in [
        json!(7),
        json!("编号"),
        json!({"list":[true, 1.25]}),
        Value::Null,
    ] {
        harness.raw(&format!("{}\n", json!({"id":id,"method":"snapshot"})));
        let response = harness.read();
        assert_eq!(response["id"], id);
        assert_eq!(response["result"]["mode"], "idle");
        harness.raw(&format!("{}\n", json!({"id":id,"method":"unknown"})));
        let response = harness.read();
        assert_eq!(response["id"], id);
        assert_eq!(response["error"]["message"], "不支持的接口方法");
    }
    drop(harness.input.take());
    harness.finish();
    assert!(service.state.lock().closed);
}

#[test]
fn test_chat_configuration_partial_updates_roundtrip() {
    let (mut h, _) = Harness::mock();
    assert_eq!(
        h.call(
            1,
            "chat.configure",
            json!({"model":" chosen ", "reasoning_effort":"high"})
        )["result"],
        true
    );
    assert_eq!(
        h.call(2, "chat.configure", json!({"context_tokens":8192}))["result"],
        true
    );
    let result = h.call(3, "configuration.get", json!({}));
    assert_eq!(result["result"]["chat_model"], "chosen");
    assert_eq!(result["result"]["chat_reasoning_effort"], "high");
    assert_eq!(result["result"]["chat_context_tokens"], 8192);
    assert_eq!(
        h.call(4, "shutdown", json!({}))["result"],
        json!({"closed":true})
    );
    h.finish();
}

#[test]
fn test_lost_output_stops_capture_without_waiting_for_input() {
    let (mut h, service) = Harness::mock();
    assert!(h.call(1, "session.start", json!({}))["result"].is_object());
    assert!(service.state.lock().active);
    let Harness {
        input,
        output,
        done,
        ..
    } = h;
    drop(output);
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut state = service.state.lock();
            service.emit(&mut state, "progress", json!({"stage":"fixture"}));
        });
    });
    done.recv_timeout(TIMEOUT)
        .expect("still waiting for stdin")
        .unwrap();
    assert!(input.is_some());
    let state = service.state.lock();
    assert!(!state.active && state.closed);
    assert_eq!(state.stops, [false]);
}

#[test]
fn output_loss_does_not_wait_indefinitely_for_a_blocked_stop() {
    struct BlockedStop {
        observer: Arc<EventObserver>,
        stopped: Sender<()>,
        release: Receiver<()>,
    }

    impl ServiceFacade for BlockedStop {
        fn stop(&self, _cancel: bool) -> Result<()> {
            self.stopped.send(()).unwrap();
            self.release.recv().unwrap();
            Ok(())
        }

        fn redact(&self, message: &str) -> String {
            message.into()
        }
    }

    let (instance, service) = bounded(1);
    let (stopped, stop_called) = bounded(1);
    let (release, resume) = bounded(1);
    let h = Harness::start(move |observer| {
        let service = Arc::new(BlockedStop {
            observer,
            stopped,
            release: resume,
        });
        instance.send(service.clone()).unwrap();
        service
    });
    let service = service.recv_timeout(TIMEOUT).unwrap();
    drop(h.output);
    (service.observer)(lc_service::ServiceEvent {
        sequence: 1,
        session_id: None,
        name: "progress".into(),
        payload: Value::Null,
    });
    stop_called.recv_timeout(TIMEOUT).unwrap();
    let outcome = h.done.recv_timeout(Duration::from_secs(7));
    release.send(()).unwrap();
    outcome.expect("blocked stop delayed process exit").unwrap();
}

#[test]
fn test_source_switch_jsonl_events_and_session_ownership() {
    let (mut h, service) = Harness::mock();
    assert_eq!(
        h.call(1, "hello", json!({}))["result"]["snapshot"]["audio_source"]["source"],
        "both"
    );
    let id = h.call(
        2,
        "session.start",
        json!({"title":"音源切换测试","selection":{"source":"system"}}),
    )["result"]["session_id"]
        .clone();
    let mut previous = "system";
    for (index, source) in ["microphone", "both", "system"].into_iter().enumerate() {
        let i = 3 + 2 * index as i64;
        let result = h.call(
            i,
            "session.source",
            json!({"source":source,"session_id":id}),
        );
        let pending = json!({"source":previous,"requested_source":source,"switching":true});
        assert_eq!(result["result"], pending);
        assert_eq!(h.events.last().unwrap()["payload"], pending);
        let snapshot = h.call(i + 1, "snapshot", json!({}));
        assert_eq!(snapshot["result"]["audio_source"], pending);
        assert_eq!(snapshot["result"]["active"], true);
        thread::scope(|scope| {
            scope.spawn(|| service.complete_source());
        });
        let completed = h.read();
        assert_eq!(
            completed["payload"],
            json!({"source":source,"requested_source":null,"switching":false,"error":""})
        );
        h.events.push(completed);
        previous = source;
    }
    assert_eq!(
        h.call(
            9,
            "session.source",
            json!({"source":"both","session_id":"old"})
        )["error"]["message"],
        "会议已切换，请重新选择音源"
    );
    assert_eq!(h.call(10, "session.stop", json!({}))["result"], true);
    assert_eq!(h.events.last().unwrap()["name"], "finished");
    assert_eq!(h.call(11, "snapshot", json!({}))["result"]["active"], false);
    assert_eq!(
        h.call(
            12,
            "session.source",
            json!({"source":"both","session_id":null})
        )["error"]["message"],
        "只能在会议录音过程中切换音源"
    );
    for (index, event) in h.events.iter().enumerate() {
        assert_eq!(event["seq"], index + 1);
        assert_eq!(event["session_id"], id);
    }
    h.call(13, "shutdown", json!({}));
    h.finish();
}

#[test]
fn test_recording_preview_and_confirm_through_router() {
    let service = Mock::new(Arc::new(|_| {}));
    service.state.lock().recording = true;
    let router = Router::new(&service);
    let preview = router
        .dispatch(
            "recordings.preview",
            json!({"mode":"none"}).as_object().unwrap(),
        )
        .unwrap();
    assert_eq!(
        preview,
        json!({"token":"fixture-token","deletion_count":1,"total_bytes":364})
    );
    let error = router
        .dispatch(
            "recordings.configure",
            json!({"mode":"none"}).as_object().unwrap(),
        )
        .unwrap_err();
    assert_eq!(error.message, "录音清理范围已变化，请重新预览并确认删除");
    assert!(service.state.lock().recording);
    let params = json!({"mode":"none","confirmation":preview["token"]});
    let result = router
        .dispatch("recordings.configure", params.as_object().unwrap())
        .unwrap();
    assert_eq!(result["recording_retention"], "none");
    assert!(!service.state.lock().recording);
}

#[test]
fn test_export_retry_protocol_preserves_summary_cursor_and_reports_warning() {
    let (mut h, mock) = Harness::mock();
    assert!(h.call(1, "meetings.open", json!({"directory":"fixtures/会议"}))["result"].is_object());
    {
        let mut state = mock.state.lock();
        state.export_fails = true;
        state.meeting.as_mut().unwrap().metadata.summary_cursor = 9;
    }
    assert_eq!(
        h.call(2, "meetings.export", json!({}))["result"],
        json!({"success":false,"error":EXPORT_WARNING})
    );
    assert_eq!(h.events.last().unwrap()["name"], "summary.export");
    assert_eq!(h.events.last().unwrap()["payload"], EXPORT_WARNING);
    let snapshot = h.call(3, "snapshot", json!({}));
    assert_eq!(
        snapshot["result"]["meeting"]["export_error"],
        EXPORT_WARNING
    );
    mock.state.lock().export_fails = false;
    assert_eq!(
        h.call(4, "meetings.export", json!({}))["result"],
        json!({"success":true,"error":""})
    );
    assert_eq!(h.events.last().unwrap()["payload"], "");
    assert_eq!(
        h.call(5, "snapshot", json!({}))["result"]["meeting"]["metadata"]["summary_cursor"],
        9
    );
    h.call(6, "shutdown", json!({}));
    h.finish();
}

#[test]
fn test_real_process_rename_full_copy_and_chat_events_step2_meeting_subset() {
    let (mut h, _) = Harness::mock();
    let directory = r"\\?\D:\fixtures\会议";
    let opened = h.call(1, "meetings.open", json!({"directory":directory}));
    let expected = if cfg!(windows) {
        r"D:\fixtures\会议"
    } else {
        directory
    };
    assert_eq!(opened["result"]["directory"], expected);
    let id = opened["result"]["metadata"]["id"].clone();
    assert_eq!(
        h.call(2, "meetings.rename", json!({"title":"中文新会议"}))["result"]["title"],
        "中文新会议"
    );
    assert_eq!(
        h.call(3, "meetings.content", json!({}))["result"]["text"]
            .as_str()
            .unwrap()
            .matches("周五完成验收。")
            .count(),
        2000
    );
    assert_eq!(
        h.call(4, "snapshot", json!({}))["result"]["meeting"]["metadata"]["summary_cursor"],
        0
    );
    let deleted = h.call(5, "meetings.delete", json!({"directory":directory}));
    assert_eq!(deleted["result"]["id"], id);
    assert_eq!(deleted["result"]["current"], true);
    assert_eq!(h.events.last().unwrap()["name"], "meeting.deleted");
    assert!(h.call(6, "snapshot", json!({}))["result"]["meeting"].is_null());
    assert_eq!(h.call(7, "meetings.list", json!({}))["result"], json!([]));
    h.call(8, "shutdown", json!({}));
    h.finish();
}

fn empty_inventory() -> ModelInventory {
    ModelInventory {
        settings: ModelSettings::default(),
        directory: "fixtures/models".into(),
        assets: Vec::new(),
        download: ModelDownload {
            target: String::new(),
            generation: 0,
            state: "idle".into(),
            message: String::new(),
            progress: None,
        },
        sources: vec!["huggingface".into()],
        runtime: "crispasr-0.8.45-lc1".into(),
    }
}

struct QueryMock {
    api_enter: Sender<&'static str>,
    inventory_enter: Sender<()>,
    devices_enter: Sender<()>,
    api_release: Receiver<()>,
    inventory_release: Receiver<()>,
    devices_release: Receiver<()>,
    cancel_release: Sender<()>,
    cancelled: Mutex<bool>,
}

impl ServiceFacade for QueryMock {
    fn api_models(&self, request: QueryApiModels) -> Result<Vec<String>> {
        assert_eq!(request.protocol, "responses");
        self.api_enter.send("models").unwrap();
        if *self.cancelled.lock() {
            return Err(ServiceError::new("cancelled", "已取消获取模型列表。"));
        }
        self.api_release.recv_timeout(TIMEOUT).unwrap();
        if *self.cancelled.lock() {
            Err(ServiceError::new("cancelled", "已取消获取模型列表。"))
        } else {
            Ok(vec!["draft-model".into()])
        }
    }

    fn agent_version(&self, connection: &Value, executable: &Value) -> Result<String> {
        assert_eq!(connection, "codex");
        assert_eq!(executable, "");
        self.api_enter.send("version").unwrap();
        Ok("fixture-version".into())
    }

    fn agent_catalog(
        &self,
        connection: &Value,
        executable: &Value,
        include_models: &Value,
    ) -> Result<Value> {
        assert_eq!(connection, "agy");
        assert_eq!(executable, "");
        assert_eq!(include_models, true);
        self.api_enter.send("catalog").unwrap();
        Err(ServiceError::not_implemented())
    }

    fn model_inventory(&self) -> Result<ModelInventory> {
        self.inventory_enter.send(()).unwrap();
        self.inventory_release.recv_timeout(TIMEOUT).unwrap();
        Ok(empty_inventory())
    }

    fn devices(&self) -> Result<Vec<DeviceDto>> {
        self.devices_enter.send(()).unwrap();
        self.devices_release.recv_timeout(TIMEOUT).unwrap();
        Ok(Vec::new())
    }

    fn stop(&self, cancel: bool) -> Result<()> {
        assert!(!cancel);
        Ok(())
    }

    fn cancel_api_queries(&self) {
        *self.cancelled.lock() = true;
        let _ = self.cancel_release.try_send(());
    }

    fn close(&self) -> Result<()> {
        assert!(*self.cancelled.lock());
        let _ = self.api_enter.send("closed");
        Ok(())
    }

    fn redact(&self, message: &str) -> String {
        message.into()
    }
}

struct QueryGate<T> {
    entered: Receiver<T>,
    release: Sender<()>,
}

fn query_gates() -> (
    Harness,
    QueryGate<&'static str>,
    QueryGate<()>,
    QueryGate<()>,
) {
    let (api_enter, api_entered) = unbounded();
    let (inventory_enter, inventory_entered) = bounded(1);
    let (devices_enter, devices_entered) = bounded(1);
    let (api_go, api_release) = bounded(1);
    let (inventory_go, inventory_release) = bounded(1);
    let (devices_go, devices_release) = bounded(1);
    let service = QueryMock {
        api_enter,
        inventory_enter,
        devices_enter,
        api_release,
        inventory_release,
        devices_release,
        cancel_release: api_go.clone(),
        cancelled: Mutex::new(false),
    };
    (
        Harness::start(move |_| Arc::new(service)),
        QueryGate {
            entered: api_entered,
            release: api_go,
        },
        QueryGate {
            entered: inventory_entered,
            release: inventory_go,
        },
        QueryGate {
            entered: devices_entered,
            release: devices_go,
        },
    )
}

#[test]
fn test_slow_model_discovery_does_not_block_control_requests() {
    let (mut h, api, inventory, devices) = query_gates();
    h.send(
        1,
        "profiles.models",
        json!({"base_url":"http://127.0.0.1/v1", "protocol":"responses"}),
    );
    assert_eq!(api.entered.recv_timeout(TIMEOUT).unwrap(), "models");
    h.send(2, "profiles.agent_version", json!({"connection":"codex"}));
    h.send(3, "profiles.agent_catalog", json!({"connection":"agy"}));
    h.send(4, "models.list", json!({}));
    inventory.entered.recv_timeout(TIMEOUT).unwrap();
    h.send(5, "devices.list", json!({}));
    devices.entered.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(h.call(6, "session.stop", json!({}))["result"], true);
    assert!(api.entered.try_recv().is_err());
    devices.release.send(()).unwrap();
    assert_eq!(h.response(5)["result"], json!([]));
    inventory.release.send(()).unwrap();
    assert_eq!(h.response(4)["result"]["runtime"], "crispasr-0.8.45-lc1");
    api.release.send(()).unwrap();
    assert_eq!(h.response(1)["result"], json!(["draft-model"]));
    assert_eq!(api.entered.recv_timeout(TIMEOUT).unwrap(), "version");
    assert_eq!(h.response(2)["result"], "fixture-version");
    assert_eq!(api.entered.recv_timeout(TIMEOUT).unwrap(), "catalog");
    assert_eq!(h.response(3)["error"]["code"], "not_implemented");
    assert_eq!(
        h.call(7, "shutdown", json!({}))["result"],
        json!({"closed":true})
    );
    h.finish();
}

#[test]
fn test_slow_model_inventory_keeps_stop_control_responsive() {
    let (mut h, _, inventory, _) = query_gates();
    h.send(1, "models.list", json!({}));
    inventory.entered.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(h.call(2, "session.stop", json!({}))["result"], true);
    inventory.release.send(()).unwrap();
    assert_eq!(h.response(1)["result"]["download"]["state"], "idle");
    h.call(3, "shutdown", json!({}));
    h.finish();
}

#[test]
fn shutdown_and_eof_cancel_api_queries_before_joining() {
    for shutdown in [true, false] {
        let (mut h, api, _, _) = query_gates();
        h.send(
            1,
            "profiles.models",
            json!({"base_url":"http://127.0.0.1/v1", "protocol":"responses"}),
        );
        api.entered.recv_timeout(TIMEOUT).unwrap();
        h.send(
            2,
            "profiles.models",
            json!({"base_url":"http://127.0.0.1/v1", "protocol":"responses"}),
        );
        if shutdown {
            h.send(3, "shutdown", json!({}));
        } else {
            drop(h.input.take());
        }
        h.finish();
        let rows: Vec<Value> = h
            .output
            .try_iter()
            .map(|line| serde_json::from_slice(&line).unwrap())
            .collect();
        assert_eq!(rows.len(), if shutdown { 3 } else { 2 });
        for id in [1, 2] {
            let row = rows.iter().find(|row| row["id"] == id).unwrap();
            assert_eq!(
                row["error"],
                json!({"code":"cancelled","message":"已取消获取模型列表。"})
            );
        }
        if shutdown {
            assert!(
                rows.iter()
                    .any(|row| row["id"] == 3 && row["result"]["closed"] == true)
            );
        }
    }
}

#[test]
fn concurrent_observers_keep_sequence_and_enqueue_order() {
    let (mut h, service) = Harness::mock();
    thread::scope(|scope| {
        for worker in 0..6 {
            let service = &service;
            scope.spawn(move || {
                for step in 0..12 {
                    let mut state = service.state.lock();
                    let sequence = state.sequence + 1;
                    service.emit(
                        &mut state,
                        "progress",
                        json!({"worker":worker,"step":step,"position":sequence}),
                    );
                }
            });
        }
    });
    let snapshot = h.call(1, "snapshot", json!({}));
    assert_eq!(snapshot["result"]["sequence"], 72);
    assert_eq!(h.events.len(), 72);
    for (index, event) in h.events.iter().enumerate() {
        assert_eq!(event["seq"], index + 1);
        assert_eq!(event["payload"]["position"], index + 1);
    }
    h.call(2, "shutdown", json!({}));
    h.finish();
}

struct SecretMock(Mock);

impl ServiceFacade for SecretMock {
    fn api_models(&self, request: QueryApiModels) -> Result<Vec<String>> {
        if request.base_url.ends_with("/invalid-model-id") {
            return Ok(vec![request.api_key]);
        }
        Err(ServiceError::new(
            "catalog_failed",
            format!("失败 {CONFIGURED_MARKER} / {}", request.api_key),
        ))
    }

    fn configuration(&self) -> Result<Configuration> {
        self.0.configuration()
    }
    fn snapshot(&self) -> Result<Snapshot> {
        let mut snapshot = self.0.snapshot()?;
        snapshot.summary_state = format!("总结 {CONFIGURED_MARKER}");
        snapshot.translation_state = format!("翻译 {CONFIGURED_MARKER}");
        Ok(snapshot)
    }
    fn close(&self) -> Result<()> {
        self.0.close()
    }
    fn redact(&self, message: &str) -> String {
        self.0.redact(message)
    }
}

#[test]
fn errors_and_source_completion_redact_credentials() {
    let mut h = Harness::start(|observer| {
        let mock = Mock::new(observer);
        {
            let mut state = mock.state.lock();
            mock.emit(
                &mut state,
                "error",
                json!(format!("采集失败 {CONFIGURED_MARKER}")),
            );
            mock.emit(&mut state, "session.source", json!({"source":"system","requested_source":null,"switching":false,"error":format!("切换失败 {CONFIGURED_MARKER}")}));
            mock.emit(
                &mut state,
                "configuration",
                json!({"api_key":CONFIGURED_MARKER}),
            );
            mock.emit(&mut state, "translation.status", json!(CONFIGURED_MARKER));
            mock.emit(
                &mut state,
                "chat.updated",
                json!({
                    "messages":[{"text":"原文","error":CONFIGURED_MARKER}],
                    "context":{"summary":"原文","error":CONFIGURED_MARKER},
                }),
            );
        }
        Arc::new(SecretMock(mock))
    });
    let rows = h.call(
        1,
        "profiles.models",
        json!({"base_url":"http://127.0.0.1/v1","api_key":DRAFT_MARKER}),
    );
    assert_eq!(
        rows["error"],
        json!({"code":"catalog_failed","message":"失败 [redacted] / [redacted]"})
    );
    assert_eq!(h.events[0]["payload"], "采集失败 [redacted]");
    assert_eq!(h.events[1]["payload"]["error"], "切换失败 [redacted]");
    assert!(h.events[2]["payload"]["api_key"] == CONFIGURED_MARKER);
    assert_eq!(h.events[3]["payload"], "[redacted]");
    assert_eq!(
        h.events[4]["payload"],
        json!({
            "messages":[{"text":"原文","error":"[redacted]"}],
            "context":{"summary":"原文","error":"[redacted]"},
        })
    );
    let hello = h.call(2, "hello", json!({}));
    assert_eq!(
        hello["result"]["configuration"]["api_key"],
        CONFIGURED_MARKER
    );
    assert_eq!(
        hello["result"]["snapshot"]["summary_state"],
        "总结 [redacted]"
    );
    assert_eq!(
        hello["result"]["snapshot"]["translation_state"],
        "翻译 [redacted]"
    );
    let snapshot = h.call(7, "snapshot", json!({}));
    assert_eq!(snapshot["result"]["summary_state"], "总结 [redacted]");
    assert_eq!(snapshot["result"]["translation_state"], "翻译 [redacted]");
    assert!(h.call(3, "configuration.get", json!({}))["result"]["api_key"] == CONFIGURED_MARKER);
    let invalid_model = h.call(
        4,
        "profiles.models",
        json!({
            "base_url":"http://127.0.0.1/invalid-model-id", "api_key":DRAFT_MARKER,
        }),
    );
    assert_eq!(
        invalid_model["error"]["message"],
        "API 返回了无效的模型 ID。"
    );
    let overlap = h.call(
        5,
        "profiles.models",
        json!({
            "base_url":"http://127.0.0.1/v1", "api_key":format!("{CONFIGURED_MARKER}-suffix"),
        }),
    );
    assert_eq!(overlap["error"]["message"], "[redacted]");
    h.call(6, "shutdown", json!({}));
    h.finish();
}

#[test]
fn nonfinite_dto_fields_are_rejected_before_conversion_to_null() {
    let (mut h, mock) = Harness::mock();
    mock.state.lock().caption = Some(CaptionEntry {
        key: "pending".into(),
        text: "fixture".into(),
        start_seconds: f64::INFINITY,
        pending: true,
    });
    assert_eq!(
        h.call(1, "snapshot", json!({}))["error"]["message"],
        "Out of range float values are not JSON compliant"
    );
    h.call(2, "shutdown", json!({}));
    h.finish();
}

#[test]
fn eof_closes_while_inventory_and_devices_are_blocked() {
    for method in ["models.list", "devices.list"] {
        let (mut h, api, inventory, devices) = query_gates();
        let gate = if method == "models.list" {
            inventory
        } else {
            devices
        };
        h.send(7, method, json!({}));
        gate.entered.recv_timeout(TIMEOUT).unwrap();
        drop(h.input.take());
        assert_eq!(
            api.entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "closed"
        );
        h.finish();
        gate.release.send(()).unwrap();
    }
}

#[test]
fn targeted_chat_reads_validate_the_meeting() {
    struct Check;
    impl ServiceFacade for Check {
        fn check_meeting_id(&self, _: &str) -> Result<()> {
            Err(ServiceError::request_failed("stale"))
        }
        fn redact(&self, message: &str) -> String {
            message.into()
        }
    }
    let mut h = Harness::start(move |_| Arc::new(Check));
    for method in ["chat.list", "chat.usage"] {
        assert_eq!(
            h.call(1, method, json!({"meeting_id":"old"}))["error"]["message"],
            "stale"
        );
    }
    drop(h.input.take());
    h.finish();
}
