use std::fs;
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use lc_asr_core::{
    AudioData, EventStream, LiveRecognizer, Sentence, StartupObserver, StreamEvent,
    StreamEventKind, TranscriptionResult, Window, WindowSegmenter,
};
use lc_capture::{
    AudioHost, AudioInput, Capture, CaptureState, CaptureStatus, Clock, Device, DeviceKind,
    InputCallback, Recording, RecordingOptions, RecordingReceiver, SessionRunner,
};
use lc_meetings::MeetingStore;
use lc_meetings::http_transport::WinHttpClient;
use lc_meetings::recordings::MeetingRecording;
use lc_meetings::store::EXPORT_ERROR;
use lc_service::runtime::{FileSession, PcmCaptureFactory};
use lc_service::{InputSelection, ModelSettings};
use serde_json::{Value, json};

use super::windows::{PROBE_DEVICE, PROBE_PCM, ProbeChild, TIMEOUT};
use super::*;

pub(super) const DESKTOP_PROBE: &str = "LC_BACKEND_DESKTOP_PROCESS_TEST";
pub(super) const REPLAY_PROBE: &str = "LC_BACKEND_TEST_REPLAY";
const SOURCE_GATE: &str = "allow-microphone";
const INPUT_READY: &str = "allow-pcm";
const RUNTIME_CLOSED: &str = "runtime-closed";
const TRANSCRIPT: &str = "进程转写。";
const PCM_FRAMES: usize = 3200;
const PCM_PATTERN: [i16; 4] = [0, 8192, 16384, -32768];

pub(super) fn service(
    options: BackendOptions,
    observer: Arc<EventObserver>,
) -> Result<Arc<dyn ServiceFacade>> {
    let mode = env::var(DESKTOP_PROBE).unwrap();
    let pcm_frames = PCM_FRAMES * options.verify_loops.unwrap_or(NonZeroU64::MIN).get() as usize;
    let options = options.into_service_options()?;
    let runtime = Arc::new(FakeRuntime {
        root: options.root.clone(),
        capture: options.capture.clone(),
        pcm_frames,
        switch_sources: mode == "source",
        loaded: AtomicBool::new(false),
    });
    Ok(Arc::new(
        DesktopService::builder(options)
            .observer(Some(observer))
            .http(Arc::new(WinHttpClient))
            .idle_timeout(Duration::from_secs(60))
            .runtime(runtime)
            .build()?,
    ))
}

#[path = "../../lc-meetings/tests/fake_agent_fixture.rs"]
mod fake_agent_fixture;

struct FakeRuntime {
    root: PathBuf,
    capture: Option<Arc<PcmCaptureFactory>>,
    pcm_frames: usize,
    switch_sources: bool,
    loaded: AtomicBool,
}

impl lc_service::runtime::Runtime for FakeRuntime {
    fn devices(&self) -> Result<Vec<Device>> {
        Ok(devices())
    }

    fn runner(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        _: &StartupObserver<'_>,
    ) -> Result<Arc<SessionRunner>> {
        self.loaded.store(true, Ordering::Release);
        let root = self.root.clone();
        let capture = self.capture.clone();
        let switch_sources = self.switch_sources;
        Ok(Arc::new(SessionRunner::new(
            Arc::new(FakeRecognizer(capture.as_ref().map(|_| self.pcm_frames))),
            || Ok(Box::new(UnusedSegmenter)),
            move || match &capture {
                Some(capture) => capture(recording.clone()),
                None if switch_sources => Ok(Arc::new(Recording::new(
                    Arc::new(FakeHost(root.join(SOURCE_GATE))),
                    Arc::new(FakeClock),
                    &selection.source,
                    RecordingOptions::default(),
                )?)),
                None => Ok(Arc::new(FakeCapture {
                    ready: root.join(INPUT_READY),
                    stopped: AtomicBool::new(false),
                })),
            },
        )))
    }

    fn transcribe_file(&self, _: FileSession<'_>) -> Result<Option<TranscriptionResult>> {
        panic!("verification should use the live session runner");
    }

    fn configure_models(&self, _: ModelSettings) -> Result<()> {
        Ok(())
    }

    fn close(&self) -> Result<()> {
        if self.loaded.swap(false, Ordering::AcqRel) {
            fs::write(self.root.join(RUNTIME_CLOSED), b"closed").unwrap();
        }
        Ok(())
    }
}

struct FakeClock;

impl Clock for FakeClock {
    fn now(&self) -> f64 {
        0.0
    }
}

fn devices() -> Vec<Device> {
    [
        ("speaker", DeviceKind::System),
        ("mic", DeviceKind::Microphone),
    ]
    .into_iter()
    .map(|(id, kind)| Device {
        id: id.into(),
        name: id.into(),
        kind,
        default: true,
        sample_rate: 16_000,
        channels: 1,
    })
    .collect()
}

struct FakeHost(PathBuf);
struct FakeInput;

impl AudioHost for FakeHost {
    fn devices(&self) -> io::Result<Vec<Device>> {
        Ok(devices())
    }

    fn open_input(
        &self,
        device: &Device,
        _: u16,
        _: u32,
        _: usize,
        _: InputCallback,
    ) -> io::Result<Box<dyn AudioInput>> {
        if device.id == "mic" {
            let deadline = Instant::now() + TIMEOUT;
            while !self.0.exists() {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "no fixture signal"));
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(Box::new(FakeInput))
    }
}

impl AudioInput for FakeInput {
    fn start(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FakeCapture {
    ready: PathBuf,
    stopped: AtomicBool,
}

impl Capture for FakeCapture {
    fn start(&self) -> lc_asr_core::Result<()> {
        Ok(())
    }

    fn status(&self) -> CaptureStatus {
        let state = if self.stopped.load(Ordering::Acquire) {
            CaptureState::Stopped
        } else {
            CaptureState::Recording
        };
        let duration = if self.ready.is_file() { 1.0 } else { 0.0 };
        CaptureStatus::new(state, duration)
    }

    fn heartbeat(&self) {}

    fn window(&self, start: f64, end: f64) -> lc_asr_core::Result<AudioData> {
        let frames = ((end - start) * 16_000.0).round() as usize;
        AudioData::from_pcm16k(vec![0.25; frames], None)
    }

    fn stop(&self) -> lc_asr_core::Result<()> {
        self.stopped.store(true, Ordering::Release);
        Ok(())
    }
}

struct UnusedSegmenter;

impl WindowSegmenter for UnusedSegmenter {
    fn start(&self) -> Option<f64> {
        None
    }

    fn feed(&mut self, _: &[f32], _: f64) -> lc_asr_core::Result<Vec<Window>> {
        unreachable!("fake stream handles the samples")
    }

    fn partial(&mut self, _: f64) -> Option<Window> {
        None
    }

    fn flush(&mut self, _: f64) -> Option<Window> {
        None
    }
}

struct FakeRecognizer(Option<usize>);

impl LiveRecognizer for FakeRecognizer {
    fn prepare(&self, _: Option<&StartupObserver<'_>>) -> lc_asr_core::Result<()> {
        Ok(())
    }

    fn create_stream(
        &self,
        _: Option<&str>,
        _: Box<dyn WindowSegmenter>,
    ) -> lc_asr_core::Result<Box<dyn EventStream + '_>> {
        Ok(Box::new(FakeStream {
            expected_frames: self.0,
            frames: 0,
            closed: false,
        }))
    }
}

struct FakeStream {
    expected_frames: Option<usize>,
    frames: usize,
    closed: bool,
}

impl EventStream for FakeStream {
    fn feed(&mut self, samples: &[f32], _: bool) -> lc_asr_core::Result<Vec<StreamEvent>> {
        if self.expected_frames.is_some() {
            for (offset, sample) in samples.iter().enumerate() {
                let expected = PCM_PATTERN[(self.frames + offset) % PCM_PATTERN.len()];
                assert_eq!(*sample, f32::from(expected) / 32768.0);
            }
        }
        self.frames += samples.len();
        // The service publishes a captions update for each returned stream batch.
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Partial,
            segment: Some(lc_asr_core::Segment::new(0, 0.0, 0.1, "进程")),
            sentence: None,
        }])
    }

    fn finish(&mut self) -> lc_asr_core::Result<Vec<StreamEvent>> {
        if let Some(expected) = self.expected_frames {
            assert_eq!(self.frames, expected);
        }
        self.closed = true;
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Sentence,
            segment: None,
            sentence: Some(Sentence {
                id: 0,
                start_seconds: 0.0,
                end_seconds: self.frames.max(1) as f64 / 16_000.0,
                text: TRANSCRIPT.into(),
                segment_ids: vec![0],
                boundary: "semantic_endpoint".into(),
            }),
        }])
    }

    fn cancel(&mut self) -> lc_asr_core::Result<()> {
        self.closed = true;
        Ok(())
    }

    fn closed(&self) -> bool {
        self.closed
    }
}

struct Process {
    child: ProbeChild,
    read: Option<Sender<()>>,
    lines: Receiver<Option<String>>,
    reader: Option<thread::JoinHandle<()>>,
    id: u64,
    events: Vec<Value>,
}

impl Process {
    fn start(fixture: &Fixture, mode: &str, device: Option<&str>, pcm: Option<&Path>) -> Self {
        let mut child = ProbeChild::start_with(fixture, |command| {
            command.env(DESKTOP_PROBE, mode);
            if mode == "replay" {
                command.env(REPLAY_PROBE, "1");
            }
            if let Some(device) = device {
                command.env(PROBE_DEVICE, device);
            }
            if let Some(pcm) = pcm {
                command.env(PROBE_PCM, pcm);
            }
        });
        let pipe = child.child().stderr.take().unwrap();
        let (read, commands) = bounded(0);
        let (send, lines) = bounded(0);
        let reader = thread::spawn(move || {
            let mut lines = BufReader::new(pipe).lines();
            for () in commands {
                let line = lines.next().transpose().unwrap();
                let eof = line.is_none();
                if send.send(line).is_err() || eof {
                    break;
                }
            }
        });
        Self {
            child,
            read: Some(read),
            lines,
            reader: Some(reader),
            id: 0,
            events: Vec::new(),
        }
    }

    fn next(&mut self) -> Option<Value> {
        self.read
            .as_ref()
            .unwrap()
            .send_timeout((), TIMEOUT)
            .unwrap();
        let line = self.lines.recv_timeout(TIMEOUT).unwrap()?;
        let frame: Value = serde_json::from_str(&line).unwrap();
        if frame["type"] == "event" {
            assert_eq!(frame["seq"], self.events.len() + 1);
            self.events.push(frame.clone());
        }
        Some(frame)
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let wire = json!({"id": self.id, "method": method, "params": params});
        writeln!(self.child.child().stdin.as_mut().unwrap(), "{wire}").unwrap();
        loop {
            let frame = self
                .next()
                .unwrap_or_else(|| panic!("child exited during {method}"));
            if frame["type"] == "response" {
                assert_eq!(frame["id"], self.id);
                return frame;
            }
        }
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let mut response = self.call(method, params);
        response
            .as_object_mut()
            .unwrap()
            .remove("result")
            .unwrap_or_else(|| panic!("{method} failed: {}", response["error"]["message"]))
    }

    fn event(&mut self, after: usize, matches: impl Fn(&Value) -> bool) -> Value {
        loop {
            if let Some(event) = self.events[after..].iter().find(|event| matches(event)) {
                return event.clone();
            }
            assert!(self.next().is_some(), "child exited before event");
        }
    }

    fn disconnect_output(&mut self) {
        drop(self.read.take());
        self.reader.take().unwrap().join().unwrap();
    }

    fn finish(mut self) -> Vec<Value> {
        while self.next().is_some() {}
        self.disconnect_output();
        let output = self.child.output();
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        self.events
    }

    fn shutdown(mut self) -> Vec<Value> {
        assert_eq!(self.result("shutdown", json!({})), json!({"closed": true}));
        self.finish()
    }
}

fn meeting_root(fixture: &Fixture) -> PathBuf {
    fixture.0.join("data/meetings")
}

fn create_wav(directory: &Path, bytes: &[u8]) -> PathBuf {
    let recording = MeetingRecording::new(directory, Arc::new(|message| panic!("{message}")), None);
    recording.append_pcm(bytes);
    recording.finish();
    recording.path().to_owned()
}

fn seed_meeting(root: &Fixture, title: &str) -> (PathBuf, i64) {
    let store = MeetingStore::create(&meeting_root(root), title).unwrap();
    let entry = store
        .append("seed:1", 0.0, 1.25, "已有转写。")
        .unwrap()
        .unwrap();
    store
        .save_summary(std::slice::from_ref(&entry), "已有总结。", "fixture")
        .unwrap();
    store.set_status("ended", true).unwrap();
    let directory = store.directory().to_owned();
    store.close().unwrap();
    (directory, entry.id)
}

fn meeting_directory(value: &Value) -> PathBuf {
    PathBuf::from(value["directory"].as_str().unwrap())
}

#[test]
fn test_saved_device_survives_real_process_restart_and_cli_override() {
    let fixture = Fixture::new();
    for (configure, cli, device) in [
        (true, None, "cpu"),
        (false, None, "cpu"),
        (false, Some("Vulkan1"), "Vulkan1"),
        (false, None, "cpu"),
    ] {
        let mut process = Process::start(&fixture, "idle", cli, None);
        if configure {
            let changed = process.result(
                "models.configure",
                json!({
                    "selected_model": "qwen-0.6b", "device": "cpu",
                }),
            );
            assert_eq!(changed["settings"]["device"], "cpu");
            assert_eq!(process.events.last().unwrap()["name"], "models.configured");
        }
        assert_eq!(
            process.result("models.list", json!({}))["settings"]["device"],
            device
        );
        process.shutdown();
        let saved = ModelSettings::load(&fixture.0.join("data/model-settings.json")).unwrap();
        assert_eq!(saved.device, "cpu");
    }
}

#[test]
fn test_export_retry_protocol_preserves_summary_cursor_and_reports_warning() {
    let fixture = Fixture::new();
    let (directory, cursor) = seed_meeting(&fixture, "导出重试");
    let blocking_path = directory.join("transcript.md.tmp");
    let mut process = Process::start(&fixture, "idle", None, None);
    let opened = process.result("meetings.open", json!({"directory": directory}));
    assert_eq!(opened["metadata"]["summary_cursor"], cursor);

    fs::create_dir(&blocking_path).unwrap();
    assert_eq!(
        process.result("meetings.export", json!({})),
        json!({
            "success": false, "error": EXPORT_ERROR,
        })
    );
    assert_eq!(process.events.last().unwrap()["name"], "summary.export");
    assert_eq!(process.events.last().unwrap()["payload"], EXPORT_ERROR);
    let snapshot = process.result("snapshot", json!({}));
    assert_eq!(snapshot["meeting"]["metadata"]["summary_cursor"], cursor);

    fs::remove_dir(&blocking_path).unwrap();
    fs::remove_file(directory.join("summaries.md")).unwrap();
    assert_eq!(
        process.result("meetings.export", json!({})),
        json!({
            "success": true, "error": "",
        })
    );
    assert_eq!(process.events.last().unwrap()["payload"], "");
    process.shutdown();

    let store = MeetingStore::open(&directory).unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, cursor);
    assert_eq!(store.summaries().unwrap()[0].text, "已有总结。");
    store.close().unwrap();
    assert!(
        fs::read_to_string(directory.join("summaries.md"))
            .unwrap()
            .contains("已有总结。")
    );
}

#[test]
fn test_real_process_rename_full_copy_and_delete_meeting() {
    let fixture = Fixture::new();
    let (directory, cursor) = seed_meeting(&fixture, "旧标题");
    let (other, _) = seed_meeting(&fixture, "另一场会议");
    let mut process = Process::start(&fixture, "idle", None, None);
    process.result("meetings.open", json!({"directory": directory}));
    assert_eq!(
        process.result("meetings.rename", json!({"title": "会议新标题"}))["title"],
        "会议新标题"
    );
    let content = process.result("meetings.content", json!({"kind": "all"}));
    let content = content["text"].as_str().unwrap();
    assert!(content.starts_with("# 会议新标题\n"));
    assert!(content.contains("已有转写。"));
    assert!(content.contains("已有总结。"));
    let store = MeetingStore::open(&directory).unwrap();
    assert_eq!(store.metadata().unwrap().title, "会议新标题");
    assert_eq!(store.metadata().unwrap().summary_cursor, cursor);
    store.close().unwrap();
    for name in ["transcript.md", "summaries.md"] {
        let markdown = fs::read_to_string(directory.join(name)).unwrap();
        assert!(markdown.starts_with("# 会议新标题\r\n"));
    }
    assert_eq!(
        process.result("meetings.delete", json!({"directory": other}))["current"],
        false
    );
    assert!(!other.exists());
    assert_eq!(
        process.result("meetings.delete", json!({"directory": directory}))["current"],
        true
    );
    assert!(!directory.exists());
    assert_eq!(
        process.events[process.events.len() - 2]["payload"]["state"],
        "idle"
    );
    assert_eq!(process.events.last().unwrap()["name"], "meeting.deleted");
    assert_eq!(process.result("meetings.list", json!({})), json!([]));
    process.shutdown();
}

#[test]
fn test_recording_preview_and_confirm_through_router() {
    let fixture = Fixture::new();
    let mut meetings = [
        seed_meeting(&fixture, "会议一").0,
        seed_meeting(&fixture, "会议二").0,
    ];
    meetings.sort_by_cached_key(|directory| {
        let store = MeetingStore::open(directory).unwrap();
        let key = (store.metadata().unwrap().started_at, directory.clone());
        store.close().unwrap();
        key
    });
    let [old, new] = meetings;
    let pcm = [0_u8; 320];
    let old_wav = create_wav(&old, &pcm);
    let new_wav = create_wav(&new, &pcm);
    let mut process = Process::start(&fixture, "idle", None, None);
    process.result("meetings.open", json!({"directory": old}));
    let policy = json!({"mode": "recent", "count": 1});
    let preview = process.result("recordings.preview", policy.clone());
    assert_eq!(preview["deletion_count"], 1);
    assert_eq!(preview["total_bytes"], 364);
    assert_eq!(
        process.call("recordings.configure", policy)["error"]["message"],
        "录音清理范围已变化，请重新预览并确认删除"
    );
    assert!(old_wav.is_file());
    assert_eq!(
        process.result(
            "recordings.configure",
            json!({
                "mode": "recent", "count": 1, "confirmation": preview["token"],
            })
        )["recording_retention"],
        "recent"
    );
    assert_eq!(process.events.last().unwrap()["name"], "meeting.recording");
    assert!(process.events.last().unwrap()["payload"]["recording_path"].is_null());
    process.shutdown();
    assert!(!old_wav.exists());
    assert!(old.join("meeting.sqlite3").is_file());
    assert_eq!(&fs::read(new_wav).unwrap()[44..], &pcm);
}

fn start_meeting(process: &mut Process) -> Value {
    let started = process.result("session.start", json!({"title": "进程会议"}));
    let id = &started["session_id"];
    process.event(0, |event| {
        event["session_id"] == *id
            && event["name"] == "state"
            && event["payload"]["state"] == "recording"
    });
    started["session_id"].clone()
}

#[test]
fn test_source_switch_jsonl_events_and_session_ownership() {
    let fixture = Fixture::new();
    let mut process = Process::start(&fixture, "source", None, None);
    process.result("schedule.set", json!({"minutes": 5, "automatic": false}));
    let first = start_meeting(&mut process);
    let offset = process.events.len();
    let pending = process.result(
        "session.source",
        json!({"source": "microphone", "session_id": first}),
    );
    assert_eq!(
        pending,
        json!({"source":"system","requested_source":"microphone","switching":true})
    );
    assert_eq!(process.events[offset]["payload"], pending);
    assert_eq!(process.events[offset]["session_id"], first);
    assert_eq!(
        process.result("snapshot", json!({}))["audio_source"],
        pending
    );
    assert_eq!(
        process.call(
            "session.source",
            json!({"source": "both", "session_id": first})
        )["error"]["message"],
        "正在切换音源，请等待完成"
    );
    fs::write(fixture.0.join(SOURCE_GATE), []).unwrap();
    let completed = process.event(offset, |event| {
        event["name"] == "session.source" && event["payload"].get("error").is_some()
    });
    assert_eq!(completed["session_id"], first);
    assert_eq!(
        completed["payload"],
        json!({"source":"microphone","requested_source":null,"switching":false,"error":""})
    );
    assert_eq!(process.result("session.stop", json!({})), true);
    process.event(offset, |event| {
        event["name"] == "finished" && event["session_id"] == first
    });

    let second = start_meeting(&mut process);
    assert_ne!(first, second);
    assert_eq!(
        process.call(
            "session.source",
            json!({"source": "both", "session_id": first})
        )["error"]["message"],
        "会议已切换，请重新选择音源"
    );
    assert_eq!(
        process.result("snapshot", json!({}))["audio_source"]["source"],
        "system"
    );
    let events = process.shutdown();
    let boundary = events
        .iter()
        .position(|event| event["session_id"] == second)
        .unwrap();
    assert!(
        events[boundary..]
            .iter()
            .all(|event| event["session_id"] == second)
    );
}

#[test]
fn verify_pcm_decodes_wav_and_transcribes_with_and_without_recording() {
    for retain in [false, true] {
        let fixture = Fixture::new();
        let pcm: Vec<_> = PCM_PATTERN
            .into_iter()
            .cycle()
            .take(PCM_FRAMES)
            .flat_map(i16::to_le_bytes)
            .collect();
        let input = create_wav(&fixture.0, &pcm);
        let mut process = Process::start(&fixture, "pcm", None, Some(&input));
        process.result("schedule.set", json!({"minutes": 5, "automatic": false}));
        if retain {
            process.result("recordings.configure", json!({"mode":"all"}));
        }
        let id = start_meeting(&mut process);
        let finished = process.event(0, |event| event["name"] == "finished");
        assert_eq!(finished["session_id"], id);
        assert!(
            process.events.iter().any(
                |event| event["name"] == "transcript" && event["payload"]["text"] == TRANSCRIPT
            )
        );

        let meeting = process.result("snapshot", json!({}))["meeting"].clone();
        let directory = meeting_directory(&meeting);
        let recording = directory.join("recording.wav");
        if retain {
            assert_eq!(
                Path::new(meeting["recording_path"].as_str().unwrap()),
                recording
            );
            let result = fs::read(recording).unwrap();
            assert_eq!(&result[..4], b"RIFF");
            assert_eq!(&result[8..12], b"WAVE");
            assert_eq!(&result[24..28], &16_000_u32.to_le_bytes());
            assert_eq!(&result[4..8], &(36 + pcm.len() as u32).to_le_bytes());
            assert_eq!(&result[40..44], &(pcm.len() as u32).to_le_bytes());
            let expected: Vec<_> = [0_i16, 8191, 16383, -32767]
                .into_iter()
                .cycle()
                .take(PCM_FRAMES)
                .flat_map(i16::to_le_bytes)
                .collect();
            assert_eq!(&result[44..], expected);
        } else {
            assert!(meeting["recording_path"].is_null());
            assert!(!recording.exists());
        }
        process.shutdown();
        assert_eq!(fs::read(fixture.0.join(RUNTIME_CLOSED)).unwrap(), b"closed");
        assert_closed_meeting(&fixture, &directory);
    }
}

#[test]
fn verify_repeat_keeps_three_paced_meetings_in_one_process() {
    let fixture = Fixture::new();
    let pcm: Vec<_> = PCM_PATTERN
        .into_iter()
        .cycle()
        .take(PCM_FRAMES)
        .flat_map(i16::to_le_bytes)
        .collect();
    let source = create_wav(&fixture.0, &pcm);
    let mut process = Process::start(&fixture, "replay", None, Some(&source));
    process.result("schedule.set", json!({"minutes": 5, "automatic": false}));
    process.result("recordings.configure", json!({"mode":"all"}));
    let mut sessions = Vec::new();
    let mut directories = Vec::new();
    for _ in 0..3 {
        let before = process.events.len();
        let id = start_meeting(&mut process);
        assert!(!sessions.contains(&id));
        sessions.push(id.clone());
        let finished = process.event(before, |event| event["name"] == "finished");
        assert_eq!(finished["session_id"], id);
        assert!(process.events[before..].iter().any(|event| {
            event["name"] == "state"
                && event["payload"]["state"] == "ended"
                && event["session_id"] == id
        }));
        assert!(
            !process.events[before..]
                .iter()
                .any(|event| event["name"] == "error")
        );

        let meeting = process.result("snapshot", json!({}))["meeting"].clone();
        let directory = meeting_directory(&meeting);
        assert!(!directories.contains(&directory));
        let recording = fs::read(directory.join("recording.wav")).unwrap();
        assert_eq!(&recording[44..], pcm.repeat(4));
        directories.push(directory);
    }
    let response = process.call("session.start", json!({"mode":"meeting"}));
    assert_eq!(response["error"]["message"], "已达到验证会议场数");
    assert!(!fixture.0.join(RUNTIME_CLOSED).exists());
    let events = process.shutdown();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["name"] == "finished")
            .count(),
        3
    );
    assert_eq!(fs::read(fixture.0.join(RUNTIME_CLOSED)).unwrap(), b"closed");
}

fn assert_closed_meeting(fixture: &Fixture, directory: &Path) {
    let path = fixture.0.join("data/desktop/startup.jsonl");
    let trace = fs::read_to_string(path).unwrap();
    assert!(trace.ends_with('\n'));
    let total: Vec<Value> = trace
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .filter(|row: &Value| row["stage"] == "startup_total")
        .collect();
    assert_eq!(total.len(), 2);
    assert_eq!(total[0]["state"], "started");
    assert_eq!(total[1]["state"], "completed");
    assert_eq!(total[0]["attempt"], total[1]["attempt"]);
    let meeting = MeetingStore::open(directory).unwrap();
    assert_eq!(meeting.metadata().unwrap().status, "ended");
    assert_eq!(meeting.entries(0, None).unwrap()[0].text, TRANSCRIPT);
    meeting.close().unwrap();
}

#[test]
fn process_shutdown_eof_and_lost_output_finish_live_session_and_close_runtime() {
    for exit in ["shutdown", "eof", "broken"] {
        let fixture = Fixture::new();
        let mut process = Process::start(&fixture, "live", None, None);
        process.result("schedule.set", json!({"minutes": 5, "automatic": false}));
        let id = start_meeting(&mut process);
        let directory = meeting_directory(&process.result("snapshot", json!({}))["meeting"]);
        if exit == "broken" {
            process.disconnect_output();
            // A capture update triggers the failed write while the parent still holds stdin open.
            let input = process.child.child().stdin.take().unwrap();
            fs::write(fixture.0.join(INPUT_READY), []).unwrap();
            let output = process.child.output();
            drop(input);
            assert!(output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("Protocol output closed; stopping capture")
            );
        } else {
            let events = if exit == "shutdown" {
                process.shutdown()
            } else {
                drop(process.child.child().stdin.take());
                process.finish()
            };
            assert_eq!(events.last().unwrap()["name"], "finished");
            assert_eq!(events.last().unwrap()["session_id"], id);
        }
        assert_eq!(fs::read(fixture.0.join(RUNTIME_CLOSED)).unwrap(), b"closed");
        assert_closed_meeting(&fixture, &directory);
    }
}

#[test]
fn captions_start_ignores_null_title() {
    let fixture = Fixture::new();
    let mut process = Process::start(&fixture, "live", None, None);
    let started = process.result("session.start", json!({"mode":"captions","title":null}));
    let id = started["session_id"].as_str().unwrap();
    process.event(0, |event| {
        event["name"] == "state"
            && event["session_id"] == id
            && event["payload"] == json!({"state":"recording","mode":"captions","active":true})
    });
    assert!(process.result("snapshot", json!({}))["meeting"].is_null());
    assert_eq!(process.result("session.stop", json!({})), true);
    process.event(0, |event| {
        event["name"] == "finished" && event["session_id"] == id
    });
    process.shutdown();
}

#[test]
fn local_translation_configuration_publishes_python_order_without_worker() {
    let fixture = Fixture::new();
    let mut process = Process::start(&fixture, "idle", None, None);
    assert_eq!(
        process.result("snapshot", json!({}))["translation_state"],
        ""
    );
    process.result("recordings.configure", json!({"mode":"all"}));
    assert_eq!(
        process
            .events
            .iter()
            .map(|event| event["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["configuration", "translation.reset", "translation.status"]
    );
    let snapshot = process.result("snapshot", json!({}));
    assert_eq!(
        snapshot["translation_state"],
        "请在 API 配置中设置翻译模型和密钥"
    );
    assert_eq!(snapshot["translations"], json!([]));
    assert_eq!(snapshot["translation_units"], json!([]));
    process.result("captions.watch", json!({"enabled":true}));
    assert_eq!(
        process.events.len(),
        3,
        "unchanged configuration should not reset"
    );
    process.result("captions.configure", json!({"enabled":false}));
    assert_eq!(process.events[3]["name"], "translation.reset");
    assert_eq!(process.events[4]["name"], "configuration");
    assert_eq!(
        process.result("snapshot", json!({}))["translation_state"],
        ""
    );
    process.shutdown();
}
