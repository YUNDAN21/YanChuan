#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use lc_asr_core::{
    AsrError, AudioData, Cancellation, EventStream, FileProgress, LiveRecognizer,
    RecognitionResult, Segment, Sentence, StartupEvent, StartupObserver, StartupState, StreamEvent,
    StreamEventKind, Timing, TranscriptionResult, WindowSegmenter,
};
use lc_asr_segment::EnergySegmenter;
use lc_capture::{
    Capture, CaptureState, CaptureStatus, Device, DeviceKind, RecordingReceiver, SessionRunner,
    SourceChange, StoppableCapture, SwitchableCapture,
};
use lc_meetings::http_transport::{
    HttpCancellation, HttpCancellationScope, HttpClient, HttpExchange, HttpRequest,
};
use lc_service::runtime::{FileSession, PcmCaptureFactory, Runtime};
use lc_service::{
    DesktopService, DesktopServiceOptions, EventObserver, InputSelection, ModelSettings, Result,
    ServiceError, ServiceEvent, ServiceFacade, StartSession, SummaryManager,
};
use parking_lot::Mutex;

pub const LIMIT: Duration = Duration::from_secs(4);
pub const TRANSCRIPT: &str = "测试完成。";

pub fn options(root: &Path) -> DesktopServiceOptions {
    DesktopServiceOptions {
        root: root.into(),
        native_library: None,
        ort_library: root.join("missing-ort.dll"),
        device: None,
        capture: None,
    }
}

pub fn service(
    root: &Path,
    runtime: Arc<FakeRuntime>,
) -> (Arc<DesktopService>, Receiver<ServiceEvent>) {
    with_options(
        options(root),
        runtime,
        Arc::new(NoHttp),
        None,
        Duration::from_secs(60),
    )
}

pub fn with_options(
    options: DesktopServiceOptions,
    runtime: Arc<FakeRuntime>,
    http: Arc<dyn HttpClient>,
    hook: Option<Arc<dyn SummaryManager>>,
    idle: Duration,
) -> (Arc<DesktopService>, Receiver<ServiceEvent>) {
    let (send, events) = unbounded();
    let observer: Arc<EventObserver> = Arc::new(move |event| {
        let _ = send.send(event);
    });
    let service =
        DesktopService::with_runtime(options, Some(observer), http, hook, idle, runtime).unwrap();
    (Arc::new(service), events)
}

pub fn request(mode: &str) -> StartSession {
    StartSession {
        mode: mode.into(),
        title: "测试会议".into(),
        selection: InputSelection::default(),
        file: None,
        resume: None,
        participants: None,
    }
}

pub fn file_request(root: &Path) -> StartSession {
    let path = root.join("file-fixture.WAV");
    std::fs::write(&path, b"fake decoder fixture").unwrap();
    StartSession {
        file: Some(path),
        ..request("file")
    }
}

pub fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !predicate() {
        assert!(Instant::now() < deadline, "timed out waiting for fixture");
        thread::sleep(Duration::from_millis(2));
    }
}

pub fn recording(service: &DesktopService) {
    until(|| service.snapshot().unwrap().state == "recording");
}

pub fn end(service: &DesktopService, cancel: bool) {
    service.stop(cancel).unwrap();
    assert!(service.wait(LIMIT));
}

pub fn after_join(events: &Receiver<ServiceEvent>, name: &str) -> Vec<ServiceEvent> {
    events
        .try_iter()
        .filter(|event| event.name == name)
        .collect()
}

pub struct Gate {
    entered: Sender<()>,
    release: Receiver<()>,
}

pub struct GateControl {
    entered: Receiver<()>,
    release: Sender<()>,
}

impl Gate {
    pub fn setup() -> (Self, GateControl) {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        (
            Self {
                entered: entered_tx,
                release: release_rx,
            },
            GateControl {
                entered: entered_rx,
                release: release_tx,
            },
        )
    }

    pub fn block(self) {
        self.entered.send(()).unwrap();
        self.release.recv_timeout(LIMIT).unwrap();
    }
}

impl GateControl {
    pub fn entered(&self) {
        self.entered.recv_timeout(LIMIT).unwrap();
    }

    pub fn release(self) {
        self.release.send(()).unwrap();
    }
}

#[derive(Default)]
pub struct FakeRuntime {
    pub configured: Mutex<Option<ModelSettings>>,
    pub capture_factory: Mutex<Option<Arc<PcmCaptureFactory>>>,
    pub prepare_gate: Mutex<Option<Gate>>,
    pub file_recognizer: Mutex<Option<lc_asr_pipeline::Recognizer>>,
    pub close_gate: Mutex<Option<Gate>>,
    pub stop_gate: Arc<Mutex<Option<Gate>>>,
    pub status_gate: Arc<Mutex<Option<Gate>>>,
    pub failure: Mutex<Option<AsrError>>,
    pub switch_failure: Arc<Mutex<Option<AsrError>>>,
    pub observers: Mutex<Vec<Arc<StartupObserver<'static>>>>,
    pub captures: Arc<AtomicUsize>,
    pub preparations: AtomicUsize,
    pub loads: AtomicUsize,
    pub closes: AtomicUsize,
    pub loaded: AtomicBool,
    pub wrote_recording: Arc<AtomicBool>,
}

impl FakeRuntime {
    fn load(&self) {
        if !self.loaded.swap(true, SeqCst) {
            self.loads.fetch_add(1, SeqCst);
        }
    }
}

impl Runtime for FakeRuntime {
    fn devices(&self) -> Result<Vec<Device>> {
        Ok(test_devices())
    }

    fn runner(
        &self,
        _selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        _progress: &StartupObserver<'_>,
    ) -> Result<Arc<SessionRunner>> {
        self.preparations.fetch_add(1, SeqCst);
        self.load();
        let failure = self.failure.lock().clone();
        let gate = Arc::new(Mutex::new(self.prepare_gate.lock().take()));
        let captures = self.captures.clone();
        let factory = self.capture_factory.lock().clone();
        let stop_gate = self.stop_gate.clone();
        let status_gate = self.status_gate.clone();
        let switch_failure = self.switch_failure.clone();
        let wrote_recording = self.wrote_recording.clone();
        Ok(Arc::new(SessionRunner::new(
            Arc::new(FakeRecognizer),
            move || {
                let prepare_gate = gate.lock().take();
                if let Some(prepare_gate) = prepare_gate {
                    prepare_gate.block();
                }
                Ok(Box::new(EnergySegmenter::default()))
            },
            move || {
                captures.fetch_add(1, SeqCst);
                if let Some(factory) = &factory {
                    return factory(recording.clone());
                }
                Ok(Arc::new(FakeCapture {
                    stopped: AtomicBool::new(false),
                    recording: recording.clone(),
                    stop_gate: stop_gate.clone(),
                    status_gate: status_gate.clone(),
                    switch_failure: switch_failure.clone(),
                    failure: failure.clone(),
                    wrote_recording: wrote_recording.clone(),
                }))
            },
        )))
    }

    fn transcribe_file(&self, session: FileSession<'_>) -> Result<Option<TranscriptionResult>> {
        self.load();
        if let Some(gate) = self.prepare_gate.lock().take() {
            gate.block();
        }
        if session.stop.is_set() {
            return Ok(None);
        }
        (session.ready)()?;
        if let Some(failure) = self.failure.lock().clone() {
            return Err(failure.into());
        }
        if let Some(recognizer) = self.file_recognizer.lock().as_ref() {
            return Ok(Some(recognizer.transcribe_file_from(
                lc_asr_core::AudioSource::Reader(session.input),
                Some(session.language),
                session.context,
                Some(session.on_segment),
                Some(session.stop),
                None,
                session.cursor,
            )?));
        }
        let sections: Vec<_> = (1..=3).map(sentence).collect();
        for (index, sentence) in sections.iter().enumerate() {
            let mut segment = Segment::new(
                sentence.id,
                sentence.start_seconds,
                sentence.end_seconds,
                TRANSCRIPT,
            );
            segment.final_ = true;
            (session.on_segment)(FileProgress {
                processed_seconds: sentence.end_seconds,
                chunks_completed: index as u64 + 1,
                segment,
                semantic_sections: vec![sentence.clone()],
            })?;
        }
        Ok(Some(TranscriptionResult {
            recognition: RecognitionResult {
                text: TRANSCRIPT.into(),
                language: "Chinese".into(),
                language_mode: "auto".into(),
                duration_seconds: 4.0,
                silent: false,
                model: "fixture".into(),
                backend: "fake".into(),
                device: None,
                dtype: None,
                timing: Timing::default(),
                warnings: Vec::new(),
            },
            segments: Vec::new(),
            semantic_sections: sections,
            chunks_completed: 3,
        }))
    }

    fn set_progress(&self, observer: Option<Arc<StartupObserver<'static>>>) {
        if let Some(observer) = observer {
            self.observers.lock().push(observer);
        }
    }

    fn configure_models(&self, settings: ModelSettings) -> Result<()> {
        let previous = self.configured.lock().replace(settings.clone());
        if previous.is_some_and(|previous| previous != settings) {
            self.close()?;
        }
        Ok(())
    }

    fn close(&self) -> Result<()> {
        let gate = self.close_gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        if self.loaded.swap(false, SeqCst) {
            self.closes.fetch_add(1, SeqCst);
        }
        Ok(())
    }
}

pub fn startup_event(stage: &str) -> StartupEvent {
    StartupEvent {
        stage: stage.into(),
        state: StartupState::Started,
        seconds: 0.0,
    }
}

pub fn test_devices() -> Vec<Device> {
    vec![
        Device {
            id: "speaker-default".into(),
            name: "系统音频".into(),
            kind: DeviceKind::System,
            default: true,
            sample_rate: 48_000,
            channels: 2,
        },
        Device {
            id: "microphone-default".into(),
            name: "麦克风".into(),
            kind: DeviceKind::Microphone,
            default: true,
            sample_rate: 16_000,
            channels: 1,
        },
    ]
}

struct FakeCapture {
    stopped: AtomicBool,
    recording: Option<Arc<dyn RecordingReceiver>>,
    stop_gate: Arc<Mutex<Option<Gate>>>,
    status_gate: Arc<Mutex<Option<Gate>>>,
    switch_failure: Arc<Mutex<Option<AsrError>>>,
    failure: Option<AsrError>,
    wrote_recording: Arc<AtomicBool>,
}

impl Capture for FakeCapture {
    fn start(&self) -> lc_asr_core::Result<()> {
        if let Some(recording) = &self.recording {
            for _ in 0..3 {
                let _ = recording.append_pcm(&[0, 1, 2, 3]);
            }
            self.wrote_recording.store(true, SeqCst);
        }
        Ok(())
    }

    fn status(&self) -> CaptureStatus {
        let gate = self.status_gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        if self.stopped.load(SeqCst) {
            CaptureStatus::new(CaptureState::Stopped, 0.25)
        } else {
            CaptureStatus::new(CaptureState::Recording, 0.0)
        }
    }

    fn heartbeat(&self) {}

    fn window(&self, start: f64, end: f64) -> lc_asr_core::Result<AudioData> {
        let count = ((end - start) * 16_000.0).round() as usize;
        AudioData::from_pcm16k(vec![0.25; count], None)
    }

    fn stop(&self) -> lc_asr_core::Result<()> {
        self.stopped.store(true, SeqCst);
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        Ok(())
    }

    fn as_switchable(&self) -> Option<&dyn SwitchableCapture> {
        Some(self)
    }

    fn as_stoppable(&self) -> Option<&dyn StoppableCapture> {
        Some(self)
    }
}

impl StoppableCapture for FakeCapture {
    fn request_stop(&self) {
        if thread::current().name() == Some("e1-stop") {
            let gate = self.stop_gate.lock().take();
            if let Some(gate) = gate {
                gate.block();
            }
        }
    }
}

impl SwitchableCapture for FakeCapture {
    fn set_source(&self, source: &str) -> lc_asr_core::Result<SourceChange> {
        Ok(SourceChange::completed(
            self.switch_failure
                .lock()
                .take()
                .map_or_else(|| Ok(source.to_owned()), Err),
        ))
    }
}

struct FakeRecognizer;

impl LiveRecognizer for FakeRecognizer {
    fn prepare(&self, observer: Option<&StartupObserver<'_>>) -> lc_asr_core::Result<()> {
        if let Some(observer) = observer {
            observer(startup_event("warmup"));
        }
        Ok(())
    }

    fn create_stream(
        &self,
        _language: Option<&str>,
        _segmenter: Box<dyn WindowSegmenter>,
    ) -> lc_asr_core::Result<Box<dyn EventStream + '_>> {
        Ok(Box::new(FakeStream(false)))
    }
}

struct FakeStream(bool);

fn sentence(id: u64) -> Sentence {
    Sentence {
        id,
        start_seconds: id as f64,
        end_seconds: id as f64 + 1.0,
        text: TRANSCRIPT.into(),
        segment_ids: vec![id],
        boundary: "semantic_endpoint".into(),
    }
}

impl EventStream for FakeStream {
    fn feed(
        &mut self,
        _samples: &[f32],
        _emit_partial: bool,
    ) -> lc_asr_core::Result<Vec<StreamEvent>> {
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Partial,
            segment: Some(Segment::new(0, 0.0, 1.0, "测试")),
            sentence: None,
        }])
    }

    fn finish(&mut self) -> lc_asr_core::Result<Vec<StreamEvent>> {
        self.0 = true;
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Sentence,
            segment: None,
            sentence: Some(sentence(0)),
        }])
    }

    fn cancel(&mut self) -> lc_asr_core::Result<()> {
        self.0 = true;
        Ok(())
    }

    fn closed(&self) -> bool {
        self.0
    }
}

pub struct NoHttp;

#[derive(Default)]
pub struct Scope {
    cancelled: AtomicBool,
    exchange: Mutex<Option<std::sync::Weak<dyn HttpCancellation>>>,
}

impl HttpCancellation for Scope {
    fn cancel(&self) {
        let exchange = {
            let exchange = self.exchange.lock();
            self.cancelled.store(true, SeqCst);
            exchange.as_ref().and_then(std::sync::Weak::upgrade)
        };
        if let Some(exchange) = exchange {
            exchange.cancel();
        }
    }
}

impl HttpCancellationScope for Scope {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(SeqCst)
    }

    fn register_exchange(&self, exchange: std::sync::Weak<dyn HttpCancellation>) {
        let mut active = self.exchange.lock();
        if self.is_cancelled() {
            drop(active);
            if let Some(exchange) = exchange.upgrade() {
                exchange.cancel();
            }
        } else {
            *active = Some(exchange);
        }
    }
}

impl HttpClient for NoHttp {
    fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope> {
        Arc::new(Scope::default())
    }
    fn prepare(&self, _: HttpRequest) -> lc_meetings::Result<Box<dyn HttpExchange>> {
        panic!("unexpected HTTP request in test")
    }
}

pub fn historical_meeting(root: &Path, title: &str) -> PathBuf {
    let store = lc_meetings::MeetingStore::create(&root.join("data/meetings"), title).unwrap();
    store.append("ref:0", 0.0, 2.0, "原文").unwrap();
    let directory = store.directory().to_owned();
    store.close().unwrap();
    directory
}

#[derive(Default)]
pub struct FakeSummary {
    pub observer: Mutex<Option<Arc<lc_meetings::worker::SummaryObserver>>>,
    pub calls: Mutex<Vec<String>>,
    pub worker: AtomicBool,
    pub busy: AtomicBool,
    pub requested: AtomicBool,
    pub retire_gate: Mutex<Option<Gate>>,
    pub failure: Mutex<Option<ServiceError>>,
}

impl SummaryManager for FakeSummary {
    fn has_worker(&self) -> bool {
        self.worker.load(SeqCst)
    }
    fn is_busy(&self) -> bool {
        self.has_worker() && self.busy.load(SeqCst)
    }
    fn is_pending(&self) -> bool {
        self.is_busy() || (self.has_worker() && self.requested.load(SeqCst))
    }
    fn ensure_worker(
        &self,
        _store: Arc<lc_meetings::MeetingStore>,
        _settings: &lc_service::MeetingSettings,
        automatic: bool,
        on_update: Arc<lc_meetings::worker::SummaryObserver>,
    ) -> Result<()> {
        self.calls.lock().push(format!("ensure:{automatic}"));
        if let Some(error) = self.failure.lock().clone() {
            return Err(error);
        }
        *self.observer.lock() = Some(on_update);
        self.worker.store(true, SeqCst);
        Ok(())
    }
    fn request(&self) -> Result<bool> {
        if self.is_pending() {
            return Ok(false);
        }
        self.busy.store(true, SeqCst);
        let observer = self.observer.lock().clone().unwrap();
        observer(lc_meetings::worker::SummaryUpdate::Busy(true));
        Ok(true)
    }
    fn close_current(&self, drain: bool) -> Result<()> {
        self.calls.lock().push(format!("close:{drain}"));
        Ok(())
    }
    fn retire(&self, store: Option<Arc<lc_meetings::MeetingStore>>) -> Result<bool> {
        let gate = self.retire_gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        self.calls.lock().push("retire".into());
        self.worker.store(false, SeqCst);
        if let Some(store) = store {
            store.close()?;
        }
        Ok(false)
    }
}
