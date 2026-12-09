use std::collections::BTreeMap;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use lc_asr_core::{
    AsrError, Cancellation, FileProgress, StartupState, StreamEvent, StreamEventKind,
};
use lc_capture::{
    DeviceKind, RecordingReceiver, SessionCallbacks, SessionLogLevel, SessionRunner, SessionState,
    StopSignal,
};
use lc_meetings::deletion::{delete_meeting, meeting_for_deletion};
use lc_meetings::http_transport::{HttpCancellationScope, HttpClient};
use lc_meetings::model_catalog::{ModelCatalogSettings, list_api_models};
use lc_meetings::path::path_to_string;
use lc_meetings::recordings::{
    MeetingRecording, apply_recording_retention, plan_recording_retention, recording_path,
};
use lc_meetings::store::{MeetingListItem, MeetingMetadata, list_meetings};
use lc_meetings::{ApiProfile, MeetingStore, PromptTemplate};
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::endpoint_assets::EndpointValidator;
use crate::events::{diagnostic, publish_locked};
use crate::models::ModelManager;
use crate::presentation::{CaptionHistory, split_subtitle};
use crate::recordings::{self, Preview, RETENTION_WARNING, Receiver};
use crate::runtime::{DesktopRuntime, FileSession, PcmCaptureFactory, Runtime};
use crate::settings::{self, Settings};
use crate::startup_trace::{StartupTrace, progress_payload};
use crate::*;

pub const MODEL_IDLE_UNLOAD_SECONDS: u64 = 10 * 60;

pub struct DesktopServiceOptions {
    pub root: PathBuf,
    pub native_library: Option<PathBuf>,
    pub ort_library: PathBuf,
    pub device: Option<String>,
    pub capture: Option<Arc<PcmCaptureFactory>>,
}

pub struct DesktopService {
    shared: Arc<Shared>,
}

struct Shared {
    data: PathBuf,
    meetings: PathBuf,
    observer: Option<Arc<EventObserver>>,
    model_manager: ModelManager,
    runtime: Arc<dyn Runtime>,
    summary: Option<Arc<dyn SummaryCoordinatorHook>>,
    http: Arc<dyn HttpClient>,
    idle_timeout: Duration,
    commands: Mutex<Commands>,
    state: Arc<Mutex<State>>,
    changed: Condvar,
    #[cfg(test)]
    hooks: TestHooks,
}

#[cfg(test)]
#[derive(Default)]
struct TestHooks {
    before_finish_recording: Mutex<Option<fn()>>,
    after_recording_settings_saved: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

struct Commands {
    worker: Option<JoinHandle<()>>,
    idle_timer: Option<Sender<()>>,
    runtime_unloaded: bool,
    recording_preview: Option<Preview>,
}

struct State {
    sequence: i64,
    id: Option<String>,
    phase: &'static str,
    mode: &'static str,
    session: Option<Session>,
    source: String,
    requested_source: Option<String>,
    meeting: Option<Meeting>,
    history: CaptionHistory,
    settings: Settings,
    model_settings: ModelSettings,
    captions_watched: bool,
    translation_configuration: Option<TranslationConfiguration>,
    translation_state: String,
    summary_state: String,
    idle_generation: u64,
    closing: bool,
    closed: Option<Result<()>>,
    queries_closed: bool,
    next_query: u64,
    api_queries: BTreeMap<u64, Arc<dyn HttpCancellationScope>>,
}

#[derive(PartialEq, Eq)]
struct TranslationConfiguration {
    enabled: bool,
    translated_display: bool,
    language: String,
    profile: Option<ApiProfile>,
}

struct Meeting {
    store: Arc<MeetingStore>,
    data: MeetingData,
}

#[derive(Clone)]
struct Session {
    stop: Arc<StopSignal>,
    cancel: Arc<StopSignal>,
    runner: Option<Arc<SessionRunner>>,
    recording: Option<Arc<MeetingRecording>>,
}

impl State {
    fn audio_source(&self) -> AudioSourceState {
        AudioSourceState {
            source: self.source.clone(),
            requested_source: self.requested_source.clone(),
            switching: self.requested_source.is_some(),
        }
    }

    fn emit(&mut self, observer: Option<&EventObserver>, name: &str, payload: Value) {
        publish_locked(
            observer,
            &mut self.sequence,
            self.id.as_deref(),
            name,
            payload,
        );
    }
}

fn payload(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("validated service event payload")
}

fn path_error(error: std::io::Error) -> ServiceError {
    ServiceError::request_failed(error.to_string())
}

fn resolved_path(path: PathBuf) -> PathBuf {
    let path = fs::canonicalize(&path).unwrap_or(path);
    match path_to_string(&path) {
        Some(text) => PathBuf::from(text.as_ref()),
        None => path,
    }
}

impl Meeting {
    fn read(store: Arc<MeetingStore>) -> Result<Self> {
        let entries = store.entries(0, None)?;
        let summaries = store.summaries()?;
        if entries
            .iter()
            .any(|entry| !entry.start_seconds.is_finite() || !entry.end_seconds.is_finite())
            || summaries
                .iter()
                .any(|entry| !entry.start_seconds.is_finite() || !entry.end_seconds.is_finite())
        {
            return Err(ServiceError::request_failed("转写时间范围无效"));
        }
        let data = MeetingData {
            directory: store.directory().to_owned(),
            metadata: store.metadata()?,
            entries,
            summaries,
            summary_errors: store.summary_errors()?,
            export_error: store.export_error(),
            recording_path: recording_path(store.directory())?,
        };
        Ok(Self { store, data })
    }
}

impl DesktopService {
    #[cfg(windows)]
    pub fn new(
        options: DesktopServiceOptions,
        observer: Option<Arc<EventObserver>>,
    ) -> Result<Self> {
        let http = Arc::new(lc_meetings::http_transport::WinHttpClient);
        Self::build(
            options,
            observer,
            http,
            None,
            Duration::from_secs(MODEL_IDLE_UNLOAD_SECONDS),
            None,
        )
    }

    /// Inject a runtime, transport and summary hook without preparing any model or device.
    pub fn with_runtime(
        options: DesktopServiceOptions,
        observer: Option<Arc<EventObserver>>,
        http: Arc<dyn HttpClient>,
        summary: Option<Arc<dyn SummaryCoordinatorHook>>,
        idle_timeout: Duration,
        runtime: Arc<dyn Runtime>,
    ) -> Result<Self> {
        Self::build(
            options,
            observer,
            http,
            summary,
            idle_timeout,
            Some(runtime),
        )
    }

    fn build(
        options: DesktopServiceOptions,
        observer: Option<Arc<EventObserver>>,
        http: Arc<dyn HttpClient>,
        summary: Option<Arc<dyn SummaryCoordinatorHook>>,
        idle_timeout: Duration,
        runtime: Option<Arc<dyn Runtime>>,
    ) -> Result<Self> {
        let root = std::path::absolute(&options.root).map_err(path_error)?;
        let root = resolved_path(root);
        let data = root.join("data");
        let meetings = data.join("meetings");
        let settings = Settings::load(&data)?;
        let validator = Arc::new(EndpointValidator::new(options.ort_library));
        let state = Arc::new(Mutex::new(State {
            sequence: 0,
            id: None,
            phase: "idle",
            mode: "idle",
            session: None,
            source: "both".into(),
            requested_source: None,
            meeting: None,
            history: CaptionHistory::new(),
            settings,
            model_settings: ModelSettings::default(),
            captions_watched: false,
            translation_configuration: None,
            translation_state: String::new(),
            summary_state: String::new(),
            idle_generation: 0,
            closing: false,
            closed: None,
            queries_closed: false,
            next_query: 0,
            api_queries: BTreeMap::new(),
        }));
        let model_manager =
            ModelManager::with_validator(root.clone(), http.clone(), validator.clone(), {
                let state = Arc::downgrade(&state);
                let observer = observer.clone();
                move |event| {
                    if let Some(state) = state.upgrade() {
                        state
                            .lock()
                            .emit(observer.as_deref(), "models.download", payload(event));
                    }
                }
            })?;
        let mut model_settings = model_manager.settings();
        if let Some(device) = options.device {
            model_settings.device = device;
            model_settings.validate()?;
        }
        state.lock().model_settings = model_settings.clone();
        let runtime = match runtime {
            Some(runtime) => {
                runtime.configure_models(model_settings)?;
                runtime
            }
            None => Arc::new(DesktopRuntime::new(
                root,
                options.native_library,
                validator,
                model_settings,
                options.capture,
            )?),
        };
        let shared = Arc::new(Shared {
            data,
            meetings,
            observer,
            model_manager,
            runtime,
            summary,
            http,
            idle_timeout,
            state,
            commands: Mutex::new(Commands {
                worker: None,
                idle_timer: None,
                runtime_unloaded: false,
                recording_preview: None,
            }),
            changed: Condvar::new(),
            #[cfg(test)]
            hooks: TestHooks::default(),
        });
        recordings::recover(&shared.meetings, |message| shared.emit_error(None, message));
        Ok(Self { shared })
    }

    /// Wait for session cleanup without holding the command lock.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut state = self.shared.state.lock();
        self.shared
            .changed
            .wait_while_for(&mut state, |state| state.session.is_some(), timeout);
        state.session.is_none()
    }
}

impl Drop for DesktopService {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl Shared {
    fn emit_locked(&self, state: &mut State, name: &str, value: Value) {
        state.emit(self.observer.as_deref(), name, value);
    }

    fn emit(&self, name: &str, value: Value) {
        self.emit_locked(&mut self.state.lock(), name, value);
    }

    fn owns_session(&self, id: &str) -> bool {
        let state = self.state.lock();
        state.session.is_some() && state.id.as_deref() == Some(id)
    }

    fn emit_session(&self, id: &str, name: &str, value: Value) {
        let mut state = self.state.lock();
        if state.session.is_some() && state.id.as_deref() == Some(id) {
            self.emit_locked(&mut state, name, value);
        }
    }

    fn redact(&self, message: &str) -> String {
        let credentials = self.state.lock().settings.credentials();
        settings::redact(message.into(), &credentials)
    }

    fn complete_source(&self, id: &str, requested: &str, result: lc_asr_core::Result<String>) {
        let result = result.map_err(|error| self.redact(&switch_error(error).message));
        let mut state = self.state.lock();
        if state.session.is_none()
            || state.id.as_deref() != Some(id)
            || state.requested_source.as_deref() != Some(requested)
        {
            return;
        }
        let error = match result {
            Ok(source) => {
                state.source = source;
                String::new()
            }
            Err(message) => message,
        };
        state.requested_source = None;
        let value = payload(AudioSourceCompletion {
            source: state.source.clone(),
            requested_source: None,
            switching: false,
            error,
        });
        self.emit_locked(&mut state, "session.source", value);
    }

    fn emit_error(&self, id: Option<&str>, message: &str) {
        let value = Value::String(self.redact(message));
        if let Some(id) = id {
            self.emit_session(id, "error", value);
        } else {
            self.emit("error", value);
        }
    }

    fn set_phase_locked(&self, state: &mut State, phase: &'static str) {
        state.phase = phase;
        let value = json!({"state": phase, "mode": state.mode, "active": state.session.is_some()});
        self.emit_locked(state, "state", value);
    }

    fn configuration_locked(&self, state: &State) -> Configuration {
        state.settings.configuration(&self.meetings)
    }

    fn publish_configuration_locked(&self, state: &mut State) -> Configuration {
        let configuration = self.configuration_locked(state);
        self.emit_locked(state, "configuration", payload(&configuration));
        configuration
    }

    // Publish the local configuration status without creating a translation worker.
    fn sync_translation_configuration_locked(&self, state: &mut State) {
        let captions = &state.settings.captions;
        let configuration = TranslationConfiguration {
            enabled: captions.enabled,
            translated_display: captions.display_mode != "original",
            language: captions.target_language.clone(),
            profile: captions
                .translation_profile(&state.settings.meeting)
                .cloned(),
        };
        if state.translation_configuration.as_ref() == Some(&configuration) {
            return;
        }

        let message = if !configuration.enabled || !configuration.translated_display {
            ""
        } else {
            match &configuration.profile {
                Some(profile) if profile.connection != "http" => "请为字幕翻译选择 HTTP API 配置",
                Some(profile) if profile.validate_for_inference("default").is_ok() => "",
                _ => "请在 API 配置中设置翻译模型和密钥",
            }
        };
        let message = message.to_owned();
        state.translation_configuration = Some(configuration);
        state.translation_state.clone_from(&message);
        self.emit_locked(state, "translation.reset", Value::Null);
        if !message.is_empty() {
            self.emit_locked(state, "translation.status", Value::String(message));
        }
    }

    fn save_settings(&self, candidate: MeetingSettings) -> Result<Configuration> {
        candidate.save(&self.data.join("meeting-settings.json"))?;
        let mut state = self.state.lock();
        state.settings.meeting = candidate;
        let configuration = self.publish_configuration_locked(&mut state);
        self.sync_translation_configuration_locked(&mut state);
        Ok(configuration)
    }

    fn meeting_store(&self) -> Result<Arc<MeetingStore>> {
        self.state
            .lock()
            .meeting
            .as_ref()
            .map(|meeting| meeting.store.clone())
            .ok_or_else(|| ServiceError::request_failed("请先打开会议"))
    }

    fn retire(&self) -> Result<()> {
        if self.state.lock().session.is_some() {
            return Err(ServiceError::request_failed("请先结束当前任务"));
        }
        if let Some(summary) = &self.summary {
            summary.retire()?;
        }
        let meeting = self.state.lock().meeting.take();
        if let Some(meeting) = meeting {
            meeting.store.close()?;
        }
        Ok(())
    }

    fn read_meeting(&self, store: Arc<MeetingStore>) -> Result<Meeting> {
        let mut meeting = Meeting::read(store)?;
        let credentials = self.state.lock().settings.credentials();
        meeting.data.export_error = settings::redact(meeting.data.export_error, &credentials);
        for error in &mut meeting.data.summary_errors {
            error.message = settings::redact(std::mem::take(&mut error.message), &credentials);
        }
        Ok(meeting)
    }

    fn load_meeting_locked(&self, state: &mut State, meeting: Meeting) -> MeetingData {
        let data = meeting.data.clone();
        state.meeting = Some(meeting);
        self.emit_locked(state, "meeting.loaded", payload(&data));
        data
    }

    fn cancel_idle_locked(commands: &mut Commands, state: &mut State) {
        commands.idle_timer = None;
        state.idle_generation += 1;
    }

    fn arm_idle(self: &Arc<Self>, commands: &mut Commands, generation: u64) {
        let (wake, wait) = bounded(0);
        let timeout = self.idle_timeout;
        let shared = Arc::downgrade(self);
        match thread::Builder::new()
            .name("desktop-model-idle-unload".into())
            .spawn(move || {
                if catch_unwind(AssertUnwindSafe(|| {
                    if wait.recv_timeout(timeout) != Err(RecvTimeoutError::Timeout) {
                        return;
                    }
                    if let Some(shared) = shared.upgrade() {
                        let mut commands = shared.commands.lock();
                        {
                            let state = shared.state.lock();
                            if state.idle_generation != generation
                                || state.session.is_some()
                                || state.closing
                            {
                                return;
                            }
                        }
                        commands.idle_timer = None;
                        if shared.close_runtime(&mut commands).is_err() {
                            diagnostic(
                                "ERROR",
                                "service",
                                format_args!("idle model unload failed"),
                            );
                        }
                    }
                }))
                .is_err()
                {
                    diagnostic(
                        "ERROR",
                        "service",
                        format_args!("idle model unload panicked"),
                    );
                }
            }) {
            Ok(_) => commands.idle_timer = Some(wake),
            Err(_) => diagnostic(
                "ERROR",
                "service",
                format_args!("Cannot schedule idle model unload"),
            ),
        }
    }

    fn close_runtime(&self, commands: &mut Commands) -> Result<()> {
        if !commands.runtime_unloaded {
            self.runtime.close()?;
            commands.runtime_unloaded = true;
        }
        Ok(())
    }

    fn active_recording_directories(&self) -> Vec<PathBuf> {
        let recording = self
            .state
            .lock()
            .session
            .as_ref()
            .and_then(|session| session.recording.clone());
        recording
            .as_ref()
            .and_then(|recording| recording.path().parent())
            .map(Path::to_owned)
            .into_iter()
            .collect()
    }

    fn publish_recording(&self, id: Option<&str>) -> Result<()> {
        let current = {
            let state = self.state.lock();
            state.meeting.as_ref().map(|meeting| {
                (
                    meeting.data.metadata.id.clone(),
                    meeting.data.directory.clone(),
                )
            })
        };
        if let Some((meeting_id, directory)) = current {
            let path = recording_path(&directory)?;
            let mut state = self.state.lock();
            if id.is_some_and(|id| state.session.is_none() || state.id.as_deref() != Some(id)) {
                return Ok(());
            }
            if let Some(meeting) = &mut state.meeting
                && meeting.data.metadata.id == meeting_id
            {
                meeting.data.recording_path.clone_from(&path);
                let info = MeetingRecordingInfo {
                    meeting_id,
                    recording_path: path,
                };
                self.emit_locked(&mut state, "meeting.recording", payload(info));
            }
        }
        Ok(())
    }

    fn recording(self: &Arc<Self>, id: &str, directory: &Path) -> Arc<MeetingRecording> {
        let error = (Arc::downgrade(self), id.to_owned());
        let available = error.clone();
        Arc::new(MeetingRecording::new(
            directory,
            Arc::new(move |message| {
                if let Some(shared) = error.0.upgrade() {
                    shared.emit_error(Some(&error.1), message);
                }
            }),
            Some(Arc::new(move || {
                if let Some(shared) = available.0.upgrade()
                    && let Err(error) = shared.publish_recording(Some(&available.1))
                {
                    shared.emit_error(Some(&available.1), &error.message);
                }
            })),
        ))
    }

    fn append(
        &self,
        id: &str,
        store: &MeetingStore,
        key: &str,
        start: f64,
        end: f64,
        text: &str,
    ) -> Result<()> {
        if let Some(entry) = store.append(key, start, end, text)? {
            let mut state = self.state.lock();
            if state.id.as_deref() == Some(id)
                && state.session.is_some()
                && let Some(meeting) = &mut state.meeting
            {
                let value = payload(&entry);
                meeting.data.entries.push(entry);
                self.emit_locked(&mut state, "transcript", value);
            }
        }
        Ok(())
    }

    fn publish_export(&self, directory: &Path, error: String, always: bool) {
        let error = self.redact(&error);
        let mut state = self.state.lock();
        if let Some(meeting) = &mut state.meeting
            && meeting.data.directory == directory
            && (always || meeting.data.export_error != error)
        {
            meeting.data.export_error.clone_from(&error);
            self.emit_locked(&mut state, "summary.export", Value::String(error));
        }
    }

    fn captions(&self, id: &str, batch: &[StreamEvent]) -> Result<()> {
        let mut state = self.state.lock();
        if state.id.as_deref() == Some(id) && state.session.is_some() {
            let update = state.history.project(batch)?;
            self.emit_locked(&mut state, "captions", payload(update));
        }
        Ok(())
    }

    fn ingest(&self, id: &str, store: Option<&MeetingStore>, batch: &[StreamEvent]) -> Result<()> {
        if let Some(store) = store {
            let _commands = self.commands.lock();
            for sentence in batch.iter().filter_map(|event| event.sentence.as_ref()) {
                self.append(
                    id,
                    store,
                    &format!("live:{}", sentence.id),
                    sentence.start_seconds,
                    sentence.end_seconds,
                    &sentence.text,
                )?;
            }
            self.publish_export(store.directory(), store.export_error(), false);
        }
        self.captions(id, batch)
    }

    fn ingest_file(&self, id: &str, store: &MeetingStore, value: FileProgress) -> Result<()> {
        let _commands = self.commands.lock();
        let item = &value.segment;
        self.append(
            id,
            store,
            &format!("file:{}", item.id),
            item.start_seconds,
            item.end_seconds,
            &item.text,
        )?;
        let mut events = vec![StreamEvent {
            kind: StreamEventKind::Final,
            segment: Some(value.segment),
            sentence: None,
        }];
        events.extend(value.semantic_sections.into_iter().map(sentence_event));
        self.captions(id, &events)?;
        if !value.processed_seconds.is_finite() {
            return Err(ServiceError::request_failed("转写时间范围无效"));
        }
        self.emit_session(id, "file.progress", json!({
            "processed_seconds": value.processed_seconds, "chunks_completed": value.chunks_completed
        }));
        Ok(())
    }

    fn ensure_summary_worker(&self, settings: &MeetingSettings, automatic: bool) -> Result<()> {
        match &self.summary {
            Some(summary) => summary.ensure_worker(automatic),
            None => settings::validate_summary(settings),
        }
    }

    fn summary_error(&self, error: ServiceError) {
        let message = self.redact(&error.message);
        let mut state = self.state.lock();
        state.summary_state.clone_from(&message);
        self.emit_locked(&mut state, "summary.error", Value::String(message));
    }

    fn ready(
        &self,
        store: Option<&MeetingStore>,
        phase: SessionState,
        trace: &StartupTrace<'_>,
    ) -> Result<()> {
        if phase == SessionState::Recording {
            trace.finish(StartupState::Completed);
            if let Some(store) = store {
                let _commands = self.commands.lock();
                {
                    let state = self.state.lock();
                    if state
                        .session
                        .as_ref()
                        .is_some_and(|session| session.stop.is_set())
                    {
                        return Ok(());
                    }
                }
                store.set_status("recording", false)?;
                let metadata = store.metadata()?;
                let settings = self.state.lock().settings.meeting.clone();
                if settings.automatic_summary.unwrap_or_default()
                    && let Err(error) = self.ensure_summary_worker(&settings, true)
                {
                    self.summary_error(error);
                }
                let mut state = self.state.lock();
                if let Some(meeting) = &mut state.meeting {
                    meeting.data.metadata = metadata;
                }
                if state.phase != "draining"
                    && state
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.stop.is_set())
                {
                    self.set_phase_locked(&mut state, "recording");
                }
                return Ok(());
            }
        }
        let mut state = self.state.lock();
        if state.phase != "draining"
            && (phase != SessionState::Recording
                || state
                    .session
                    .as_ref()
                    .is_some_and(|session| !session.stop.is_set()))
        {
            self.set_phase_locked(&mut state, phase.as_str());
        }
        Ok(())
    }

    fn run(
        self: Arc<Self>,
        id: String,
        request: StartSession,
        session: Session,
        store: Option<Arc<MeetingStore>>,
    ) {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.run_transcription(&id, &request, &session, store.as_deref());
        }));
        if outcome.is_err() && self.owns_session(&id) {
            let mut commands = self.commands.lock();
            self.emit_error(Some(&id), "转写收尾异常");
            let _ = catch_unwind(AssertUnwindSafe(|| self.runtime.set_progress(None)));
            if let Some(recording) = &session.recording {
                let _ = catch_unwind(AssertUnwindSafe(|| recording.finish()));
            }
            if let Some(store) = store.as_deref() {
                let _ = catch_unwind(AssertUnwindSafe(|| self.finish_meeting_status(store, true)));
            }
            self.complete_session(&mut commands, true);
        }
    }

    fn run_transcription(
        self: &Arc<Self>,
        id: &str,
        request: &StartSession,
        session: &Session,
        store: Option<&MeetingStore>,
    ) {
        let started = Instant::now();
        diagnostic(
            "INFO",
            "service",
            format_args!(
                "session started mode={} source={} language={}",
                request.mode,
                if request.file.is_some() {
                    "file"
                } else {
                    &request.selection.source
                },
                request.selection.language,
            ),
        );
        let failure = |error: &ServiceError| {
            let message = self.redact(&error.message);
            let code = self.redact(&error.code);
            diagnostic(
                "WARNING",
                "service",
                format_args!(
                    "session failed mode={} code={code} type={} after={:.1}s message={message}",
                    request.mode,
                    if code == "request_failed" {
                        "RuntimeError"
                    } else {
                        "ASRError"
                    },
                    started.elapsed().as_secs_f64(),
                ),
            );
            self.emit_session(id, "error", Value::String(message));
        };
        let session_result = catch_unwind(AssertUnwindSafe(|| {
            let weak = Arc::downgrade(self);
            let trace_id = id.to_owned();
            let trace = Arc::new(StartupTrace::new(
                self.data.join("desktop").join("startup.jsonl"),
                move |event| {
                    if let Some(shared) = weak.upgrade()
                        && let Ok(value) = progress_payload(&event)
                    {
                        shared.emit_session(&trace_id, "progress", value);
                    }
                },
            ));
            let progress = {
                let trace = trace.clone();
                let weak = Arc::downgrade(self);
                let id = id.to_owned();
                Arc::new(move |event| {
                    if weak
                        .upgrade()
                        .is_some_and(|shared| shared.owns_session(&id))
                    {
                        trace.emit(event);
                    }
                })
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                self.runtime.set_progress(Some(progress.clone()));
                self.run_session(id, request, session, store, &trace, &*progress)
            }))
            .unwrap_or_else(|_| Err(ServiceError::request_failed("转写线程异常")));
            let result = result.or_else(|error| {
                if error.code == "cancelled" {
                    Ok(())
                } else {
                    Err(error)
                }
            });
            if let Err(error) = &result {
                failure(error);
            }
            trace.finish(if result.is_err() {
                StartupState::Failed
            } else {
                StartupState::Completed
            });
            result
        }))
        .unwrap_or_else(|_| {
            let error = ServiceError::request_failed("转写线程异常");
            failure(&error);
            Err(error)
        });

        let mut failed = session_result.is_err();
        let entries = store.and_then(|store| store.last_entry().ok()).unwrap_or(0);
        let outcome = if failed {
            "error"
        } else if session.cancel.is_set() {
            "cancelled"
        } else {
            "completed"
        };
        diagnostic(
            "INFO",
            "service",
            format_args!(
                "session ended mode={} result={outcome} after={:.1}s entries={entries}",
                request.mode,
                started.elapsed().as_secs_f64(),
            ),
        );

        let mut commands = self.commands.lock();
        self.runtime.set_progress(None);
        let finished = self.finish_meeting(store, failed);
        if let Err(error) = finished {
            failed = true;
            self.emit_error(Some(id), &error.message);
        }
        if let Some(recording) = &session.recording {
            #[cfg(test)]
            if let Some(before_finish) = self.hooks.before_finish_recording.lock().take() {
                before_finish();
            }
            recording.finish();
            let settings = self.state.lock().settings.meeting.clone();
            if settings.recording_retention == "recent"
                && apply_recording_retention(
                    &self.meetings,
                    "recent",
                    settings.recording_retention_count,
                    &[],
                    None,
                )
                .is_err()
            {
                self.emit_error(Some(id), RETENTION_WARNING);
            }
            if let Err(error) = self.publish_recording(Some(id)) {
                self.emit_error(Some(id), &error.message);
            }
        }

        self.complete_session(&mut commands, failed);
    }

    fn complete_session(self: &Arc<Self>, commands: &mut Commands, failed: bool) {
        let (generation, closing, session) = {
            let mut state = self.state.lock();
            let session = state.session.take();
            state.requested_source = None;
            self.set_phase_locked(&mut state, if failed { "error" } else { "ended" });
            Self::cancel_idle_locked(commands, &mut state);
            self.emit_locked(&mut state, "finished", Value::Null);
            self.changed.notify_all();
            (state.idle_generation, state.closing, session)
        };
        drop(session);
        if !closing {
            self.arm_idle(commands, generation);
        }
    }

    fn run_session(
        &self,
        id: &str,
        request: &StartSession,
        session: &Session,
        store: Option<&MeetingStore>,
        trace: &StartupTrace<'_>,
        progress: &lc_asr_core::StartupObserver<'_>,
    ) -> Result<()> {
        if let Some(path) = &request.file {
            let store = store.expect("file sessions own a meeting");
            let mut on_segment = |value| {
                self.ingest_file(id, store, value)
                    .map_err(|error| AsrError::new(error.code, error.message))
            };
            let result = self.runtime.transcribe_file(FileSession {
                path,
                language: &request.selection.language,
                stop: &session.stop,
                progress,
                ready: &mut || self.ready(Some(store), SessionState::Recording, trace),
                on_segment: &mut on_segment,
            })?;
            if let Some(result) = result {
                let events: Vec<_> = result
                    .semantic_sections
                    .into_iter()
                    .map(sentence_event)
                    .collect();
                self.captions(id, &events)?;
            }
        } else {
            let recording = session.recording.as_ref().map(|recording| {
                Arc::new(Receiver(recording.clone())) as Arc<dyn RecordingReceiver>
            });
            let runner = self
                .runtime
                .runner(request.selection.clone(), recording, progress)?;
            if let Some(session) = &mut self.state.lock().session {
                session.runner = Some(runner.clone());
            }
            let callback_error = std::cell::RefCell::new(None);
            let fail = |result: Result<()>| {
                if let Err(error) = result
                    && callback_error.borrow().is_none()
                {
                    *callback_error.borrow_mut() = Some(error);
                    session.cancel.set();
                }
            };
            let mut ingest = |batch: Vec<StreamEvent>| {
                if callback_error.borrow().is_none() {
                    fail(self.ingest(id, store, &batch));
                }
            };
            let mut ready = |phase| fail(self.ready(store, phase, trace));
            let mut warn = |message: &str| self.emit_error(Some(id), message);
            let mut log = |level, message: &str| {
                let message = self.redact(message);
                let level = match level {
                    SessionLogLevel::Info => "INFO",
                    SessionLogLevel::Warning => "WARNING",
                };
                diagnostic(level, "session", format_args!("{message}"));
            };
            let mut callbacks = SessionCallbacks::new(&mut ingest, &mut ready);
            callbacks.on_progress = Some(progress);
            callbacks.on_warning = Some(&mut warn);
            callbacks.on_log = Some(&mut log);
            let result = runner.run(
                &request.selection.language,
                &session.stop,
                &*session.cancel,
                callbacks,
            );
            if let Some(error) = callback_error.into_inner() {
                return Err(error);
            }
            result?;
        }
        Ok(())
    }

    fn finish_meeting_status(&self, store: &MeetingStore, failed: bool) -> Result<()> {
        store.set_status(if failed { "error" } else { "ended" }, true)?;
        let metadata = store.metadata()?;
        if let Some(meeting) = &mut self.state.lock().meeting {
            meeting.data.metadata = metadata;
        }
        Ok(())
    }

    fn finish_meeting(&self, store: Option<&MeetingStore>, failed: bool) -> Result<()> {
        if let Some(store) = store {
            self.finish_meeting_status(store, failed)?;
            self.publish_export(store.directory(), store.export_error(), true);
            let settings = self.state.lock().settings.meeting.clone();
            let automatic = settings.automatic_summary.unwrap_or_default();
            if automatic
                || self
                    .summary
                    .as_ref()
                    .is_some_and(|summary| summary.has_worker())
            {
                let result = self.ensure_summary_worker(&settings, false).and_then(|()| {
                    self.summary
                        .as_ref()
                        .map_or(Ok(()), |summary| summary.close_current(automatic))
                });
                if let Err(error) = result {
                    self.summary_error(error);
                }
            }
        }
        Ok(())
    }
}

fn sentence_event(sentence: lc_asr_core::Sentence) -> StreamEvent {
    StreamEvent {
        kind: StreamEventKind::Sentence,
        segment: None,
        sentence: Some(sentence),
    }
}

fn validate_source(source: &str) -> Result<()> {
    if matches!(source, "system" | "microphone" | "both") {
        Ok(())
    } else {
        Err(ServiceError::request_failed("不支持的音源"))
    }
}

fn switch_error(error: AsrError) -> ServiceError {
    if matches!(
        (error.code.as_str(), error.message.as_str()),
        ("invalid_options", "音源必须为 system、microphone 或 both")
            | (
                "capture_unavailable",
                "当前没有正在采集的音频" | "当前采集器不支持切换音源"
            )
    ) {
        ServiceError::request_failed(error.message)
    } else {
        error.into()
    }
}

impl ServiceFacade for DesktopService {
    fn configuration(&self) -> Result<Configuration> {
        Ok(self.shared.configuration_locked(&self.shared.state.lock()))
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let shared = &self.shared;
        let summary_busy = shared
            .summary
            .as_ref()
            .is_some_and(|hook| hook.has_worker() && hook.is_busy());
        let state = shared.state.lock();
        Ok(Snapshot {
            sequence: state.sequence,
            session_id: state.id.clone(),
            state: state.phase.into(),
            mode: state.mode.into(),
            active: state.session.is_some(),
            audio_source: state.audio_source(),
            summary_busy,
            summary_state: state.summary_state.clone(),
            meeting: state.meeting.as_ref().map(|meeting| meeting.data.clone()),
            captions: state.history.confirmed().to_vec(),
            pending: state.history.pending(),
            translation_units: Vec::new(),
            translations: Vec::new(),
            translation_state: state.translation_state.clone(),
        })
    }

    fn devices(&self) -> Result<Vec<DeviceDto>> {
        self.shared
            .runtime
            .devices()
            .map(|devices| {
                devices
                    .into_iter()
                    .map(|device| DeviceDto {
                        id: device.id,
                        name: device.name,
                        kind: match device.kind {
                            DeviceKind::Microphone => "microphone",
                            DeviceKind::System => "system",
                        }
                        .into(),
                        default: device.default,
                        sample_rate: device.sample_rate,
                        channels: device.channels,
                    })
                    .collect()
            })
            .map_err(|error| ServiceError::new(error.code, self.redact(&error.message)))
    }

    fn start(&self, mut request: StartSession) -> Result<StartedSession> {
        let mode = match request.mode.as_str() {
            "meeting" => "meeting",
            "file" => "file",
            "captions" => "captions",
            _ => return Err(ServiceError::request_failed("不支持的任务类型")),
        };
        validate_source(&request.selection.source)?;
        if !matches!(
            request.selection.language.as_str(),
            "auto" | "zh" | "ja" | "en"
        ) {
            return Err(ServiceError::request_failed("不支持的语言"));
        }
        if mode == "file" {
            let invalid_file = || ServiceError::request_failed("请选择 WAV 或 FLAC 录音");
            let path = request.file.as_ref().ok_or_else(|| ServiceError::request_failed(
                "argument should be a str or an os.PathLike object where __fspath__ returns a str, not 'NoneType'"
            ))?;
            let path = fs::canonicalize(path).map_err(|_| invalid_file())?;
            if !path.is_file()
                || !path.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("wav") || extension.eq_ignore_ascii_case("flac")
                })
            {
                return Err(invalid_file());
            }
            request.file = Some(path);
        } else if request.file.is_some() {
            return Err(ServiceError::request_failed("文件输入须使用 file 任务类型"));
        }

        let shared = &self.shared;
        let mut commands = shared.commands.lock();
        if shared.state.lock().closing {
            return Err(ServiceError::request_failed("应用正在退出"));
        }
        shared.retire()?;
        if let Some(worker) = commands.worker.take() {
            let _ = worker.join();
        }
        let id = Uuid::new_v4().simple().to_string();
        let meeting = if mode == "captions" {
            None
        } else {
            let store = Arc::new(MeetingStore::create(&shared.meetings, &request.title)?);
            Some(shared.read_meeting(store)?)
        };
        let recording = if mode == "meeting"
            && shared.state.lock().settings.meeting.recording_retention != "none"
        {
            meeting
                .as_ref()
                .map(|meeting| shared.recording(&id, &meeting.data.directory))
        } else {
            None
        };
        let store = meeting.as_ref().map(|meeting| meeting.store.clone());
        let session = Session {
            stop: Arc::default(),
            cancel: Arc::default(),
            runner: None,
            recording,
        };
        {
            let mut state = shared.state.lock();
            Shared::cancel_idle_locked(&mut commands, &mut state);
            commands.runtime_unloaded = false;
            state.id = Some(id.clone());
            state.mode = mode;
            state.source.clone_from(&request.selection.source);
            state.requested_source = None;
            if let Some(meeting) = meeting {
                shared.load_meeting_locked(&mut state, meeting);
            }
            state.history = CaptionHistory::new();
            state.translation_state.clear();
            shared.emit_locked(&mut state, "captions.reset", Value::Null);
            shared.emit_locked(
                &mut state,
                "captions",
                json!({"confirmed": [], "pending": null}),
            );
            state.session = Some(session.clone());
            shared.set_phase_locked(&mut state, "preparing");
            let source = payload(state.audio_source());
            shared.emit_locked(&mut state, "session.source", source);
        }
        let worker = {
            let id = id.clone();
            let shared = shared.clone();
            let store = store.clone();
            let session = session.clone();
            thread::Builder::new()
                .name("desktop-transcription".into())
                .spawn(move || shared.run(id, request, session, store))
        };
        match worker {
            Ok(worker) => commands.worker = Some(worker),
            Err(_) => {
                let message = "无法启动转写线程";
                let _ = shared.finish_meeting(store.as_deref(), true);
                shared.emit_error(Some(&id), message);
                let mut state = shared.state.lock();
                state.session = None;
                shared.set_phase_locked(&mut state, "error");
                shared.emit_locked(&mut state, "finished", Value::Null);
                shared.changed.notify_all();
                return Err(ServiceError::request_failed(message));
            }
        }
        Ok(StartedSession { session_id: id })
    }

    fn set_source(&self, source: &str, session_id: Option<&str>) -> Result<AudioSourceState> {
        validate_source(source)?;
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let (id, runner) = {
            let state = shared.state.lock();
            if session_id.is_some() && session_id != state.id.as_deref() {
                return Err(ServiceError::request_failed("会议已切换，请重新选择音源"));
            }
            let runner = state
                .session
                .as_ref()
                .filter(|session| {
                    state.mode == "meeting" && state.phase == "recording" && !session.stop.is_set()
                })
                .and_then(|session| session.runner.clone())
                .ok_or_else(|| ServiceError::request_failed("只能在会议录音过程中切换音源"))?;
            if state.requested_source.is_some() {
                return Err(ServiceError::request_failed("正在切换音源，请等待完成"));
            }
            if state.source == source {
                return Ok(state.audio_source());
            }
            (state.id.clone().expect("active session id"), runner)
        };
        let change = runner
            .set_source(source)
            .map_err(switch_error)
            .map_err(|error| ServiceError::new(error.code, shared.redact(&error.message)))?;
        {
            let mut state = shared.state.lock();
            state.requested_source = Some(source.into());
            let value = payload(state.audio_source());
            shared.emit_locked(&mut state, "session.source", value);
        }
        let weak = Arc::downgrade(shared);
        let source = source.to_owned();
        change.on_complete(move |result| {
            if let Some(shared) = weak.upgrade() {
                shared.complete_source(&id, &source, result);
            }
        });
        Ok(shared.state.lock().audio_source())
    }

    fn stop(&self, cancel: bool) -> Result<()> {
        let shared = &self.shared;
        let (runner, signal) = {
            let state = shared.state.lock();
            let Some(session) = &state.session else {
                return Ok(());
            };
            if cancel {
                session.cancel.set();
            }
            session.stop.set();
            (session.runner.clone(), session.stop.clone())
        };
        if let Some(runner) = runner {
            runner.request_stop();
        }
        let mut state = shared.state.lock();
        if state
            .session
            .as_ref()
            .is_some_and(|session| Arc::ptr_eq(&session.stop, &signal))
            && !matches!(state.phase, "draining" | "ended" | "error")
        {
            shared.set_phase_locked(&mut state, "draining");
        }
        Ok(())
    }

    fn list_meetings(&self) -> Result<Vec<MeetingListItem>> {
        Ok(list_meetings(&self.shared.meetings)?)
    }

    fn open_meeting(&self, directory: &Path) -> Result<MeetingData> {
        let shared = &self.shared;
        let outside = || ServiceError::request_failed("会议记录不在当前项目的记录目录中");
        let candidate = std::path::absolute(directory).map_err(path_error)?;
        let directory = resolved_path(candidate);
        let parent = directory.parent().ok_or_else(outside)?;
        let parent = resolved_path(parent.to_owned());
        let root = resolved_path(shared.meetings.clone());
        if parent != root {
            return Err(outside());
        }
        if !directory.join("meeting.sqlite3").is_file() {
            return Err(ServiceError::request_failed("会议记录不存在"));
        }
        let _commands = shared.commands.lock();
        if shared.state.lock().closing {
            return Err(ServiceError::request_failed("应用正在退出"));
        }
        shared.retire()?;
        let store = Arc::new(MeetingStore::open(&directory)?);
        store.retry_export();
        let meeting = shared.read_meeting(store)?;
        Ok(shared.load_meeting_locked(&mut shared.state.lock(), meeting))
    }

    fn rename_meeting(&self, title: &str) -> Result<MeetingMetadata> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let store = shared.meeting_store()?;
        let metadata = store.rename(title)?;
        {
            let mut state = shared.state.lock();
            if let Some(meeting) = &mut state.meeting {
                meeting.data.metadata = metadata.clone();
            }
            shared.emit_locked(&mut state, "meeting.renamed", payload(&metadata));
        }
        shared.publish_export(store.directory(), store.export_error(), true);
        Ok(metadata)
    }

    fn delete_meeting(&self, directory: &Path) -> Result<DeletedMeeting> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        if shared.state.lock().closing {
            return Err(ServiceError::request_failed("应用正在退出"));
        }
        let target = meeting_for_deletion(&shared.meetings, directory)?;
        let directory = match path_to_string(&target.directory) {
            Some(text) => PathBuf::from(text.as_ref()),
            None => target.directory.clone(),
        };
        let current = shared
            .state
            .lock()
            .meeting
            .as_ref()
            .is_some_and(|meeting| meeting.data.directory == directory);
        if current {
            if shared
                .summary
                .as_ref()
                .is_some_and(|worker| worker.has_worker() && worker.is_busy())
            {
                return Err(ServiceError::request_failed(
                    "该会议正在总结，请等总结完成后再删除",
                ));
            }
            shared.retire()?;
        }
        let deleted = match delete_meeting(&shared.meetings, &target.directory) {
            Ok(deleted) => deleted,
            Err(_) => {
                if current
                    && target.directory.join("meeting.sqlite3").is_file()
                    && let Ok(store) = MeetingStore::open(&directory)
                    && let Ok(meeting) = shared.read_meeting(Arc::new(store))
                {
                    shared.load_meeting_locked(&mut shared.state.lock(), meeting);
                }
                return Err(ServiceError::request_failed(
                    "删除失败，请关闭占用会议文件的程序后重试",
                ));
            }
        };
        let deleted = DeletedMeeting {
            id: deleted.id,
            title: deleted.title,
            directory: deleted.directory,
            current,
        };
        let mut state = shared.state.lock();
        if current {
            state.summary_state.clear();
            state.mode = "idle";
            state.id = None;
            shared.set_phase_locked(&mut state, "idle");
        }
        shared.emit_locked(&mut state, "meeting.deleted", payload(&deleted));
        Ok(deleted)
    }

    fn meeting_content(&self, kind: &str) -> Result<MeetingContent> {
        let _commands = self.shared.commands.lock();
        Ok(MeetingContent {
            text: self.shared.meeting_store()?.content(kind)?,
        })
    }

    fn export_meeting(&self) -> Result<ExportStatus> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let store = shared.meeting_store()?;
        let success = store.retry_export();
        let error = store.export_error();
        shared.publish_export(store.directory(), error.clone(), true);
        Ok(ExportStatus {
            success,
            error: shared.redact(&error),
        })
    }

    fn configure_schedule(&self, minutes: i64, automatic: bool) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let (settings, active) = {
            let state = shared.state.lock();
            (
                state.settings.meeting.clone(),
                state.session.is_some() && state.meeting.is_some(),
            )
        };
        let candidate = settings.with_schedule(minutes, automatic)?;
        shared.save_settings(candidate.clone())?;
        if automatic
            && active
            && !shared
                .summary
                .as_ref()
                .is_some_and(|hook| hook.has_worker())
        {
            shared.ensure_summary_worker(&candidate, true)?;
        }
        Ok(())
    }

    fn preview_recording_retention(
        &self,
        mode: &str,
        count: i64,
    ) -> Result<RecordingRetentionPreview> {
        let shared = &self.shared;
        let mut commands = shared.commands.lock();
        let (preview, dto) = Preview::create(
            &shared.meetings,
            mode,
            count,
            &shared.active_recording_directories(),
        )?;
        commands.recording_preview = Some(preview);
        Ok(dto)
    }

    fn configure_recording_retention(
        &self,
        mode: &str,
        count: i64,
        confirmation: Option<&str>,
    ) -> Result<Configuration> {
        let shared = &self.shared;
        let mut commands = shared.commands.lock();
        let active = shared.active_recording_directories();
        let plan = plan_recording_retention(&shared.meetings, mode, count, &active)?;
        Preview::confirm(
            commands.recording_preview.as_ref(),
            confirmation,
            mode,
            count,
            &plan,
        )?;
        let mut settings = shared.state.lock().settings.meeting.clone();
        settings.recording_retention = mode.into();
        settings.recording_retention_count = count;
        let configuration = shared.save_settings(settings)?;
        #[cfg(test)]
        if let Some(after_save) = shared.hooks.after_recording_settings_saved.lock().take() {
            after_save();
        }
        commands.recording_preview = None;
        apply_recording_retention(&shared.meetings, mode, count, &active, Some(&plan))?;
        shared.publish_recording(None)?;
        Ok(configuration)
    }

    fn model_inventory(&self) -> Result<ModelInventory> {
        let device = self.shared.state.lock().model_settings.device.clone();
        Ok(self.shared.model_manager.inventory(Some(&device)))
    }

    fn configure_models(&self, request: ConfigureModels) -> Result<ModelInventory> {
        let shared = &self.shared;
        let mut commands = shared.commands.lock();
        let current = {
            let state = shared.state.lock();
            if state.closing {
                return Err(ServiceError::request_failed("应用正在退出"));
            }
            if state.session.is_some() {
                return Err(ServiceError::request_failed(
                    "请先停止转写，再切换模型、推理设备或目录",
                ));
            }
            state.model_settings.clone()
        };
        let settings = ModelSettings::from_request(request, &current.device);
        shared.model_manager.configure(settings.clone())?;
        if settings != current {
            {
                let mut state = shared.state.lock();
                Shared::cancel_idle_locked(&mut commands, &mut state);
            }
            let result = shared.runtime.configure_models(settings.clone());
            shared.state.lock().model_settings = settings.clone();
            commands.runtime_unloaded = result.is_ok();
            result?;
        }
        let inventory = shared.model_manager.inventory(Some(&settings.device));
        shared.emit("models.configured", json!({"device": settings.device}));
        Ok(inventory)
    }

    fn download_models(&self) -> Result<ModelDownload> {
        let _commands = self.shared.commands.lock();
        if self.shared.state.lock().closing {
            return Err(ServiceError::request_failed("应用正在退出"));
        }
        self.shared.model_manager.start()
    }

    fn cancel_models(&self) -> Result<()> {
        self.shared.model_manager.cancel();
        Ok(())
    }

    fn set_api_profiles(&self, profiles: Vec<ApiProfile>, selected_id: &str) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let settings = shared.state.lock().settings.meeting.clone();
        let candidate = settings.with_profiles(profiles, selected_id)?;
        settings::validate_summary(&candidate)?;
        shared.save_settings(candidate)?;
        Ok(())
    }

    fn select_api_profile(&self, id: &str) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let settings = shared.state.lock().settings.meeting.clone();
        let candidate = settings.with_profiles(settings.api_profiles.clone(), id)?;
        settings::validate_summary(&candidate)?;
        shared.save_settings(candidate)?;
        Ok(())
    }

    fn api_models(&self, request: QueryApiModels) -> Result<Vec<String>> {
        let shared = &self.shared;
        let cancelled = || ServiceError::new("cancelled", "已取消获取模型列表。");
        if shared.state.lock().queries_closed {
            return Err(cancelled());
        }
        let scope = shared.http.cancellation_scope();
        let query = {
            let mut state = shared.state.lock();
            if state.queries_closed {
                return Err(cancelled());
            }
            state.next_query += 1;
            let query = state.next_query;
            state.api_queries.insert(query, scope.clone());
            query
        };
        let settings = ModelCatalogSettings {
            base_url: request.base_url,
            api_key: request.api_key,
            protocol: request.protocol,
        };
        let result = catch_unwind(AssertUnwindSafe(|| {
            list_api_models(&*shared.http, &settings, &*scope)
        }));
        {
            let mut state = shared.state.lock();
            state.api_queries.remove(&query);
            if state.queries_closed {
                return Err(cancelled());
            }
        }
        let result = result.map_err(|_| {
            ServiceError::request_failed("获取模型列表连接失败或超时，请检查地址后重试。")
        })?;
        result.map_err(|error| {
            let credentials = shared.state.lock().settings.credentials();
            let mut message = settings::redact(error.message, &credentials);
            if !settings.api_key.is_empty() {
                message = message.replace(&settings.api_key, "[redacted]");
            }
            ServiceError::new(error.code, message)
        })
    }

    fn cancel_api_queries(&self) {
        let scopes = {
            let mut state = self.shared.state.lock();
            state.queries_closed = true;
            std::mem::take(&mut state.api_queries)
        };
        for scope in scopes.into_values() {
            scope.cancel();
        }
    }

    fn set_templates(&self, templates: Vec<PromptTemplate>, selected_id: &str) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let settings = shared.state.lock().settings.meeting.clone();
        shared.save_settings(settings.with_templates(templates, selected_id)?)?;
        Ok(())
    }

    fn default_templates(&self) -> Result<Vec<PromptTemplate>> {
        Ok(settings::default_templates())
    }

    fn set_appearance(&self, mode: &str) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let mut appearance = shared.state.lock().settings.appearance.clone();
        appearance.mode = mode.into();
        appearance.save(&shared.data.join("meeting-appearance.json"))?;
        let mut state = shared.state.lock();
        state.settings.appearance = appearance;
        shared.emit_locked(&mut state, "appearance", json!(mode));
        Ok(())
    }

    fn configure_window(&self, close_to_tray: bool) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let mut appearance = shared.state.lock().settings.appearance.clone();
        appearance.close_to_tray = close_to_tray;
        appearance.save(&shared.data.join("meeting-appearance.json"))?;
        let mut state = shared.state.lock();
        state.settings.appearance = appearance;
        shared.publish_configuration_locked(&mut state);
        Ok(())
    }

    fn configure_captions(&self, settings: CaptionSettings) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let meeting = shared.state.lock().settings.meeting.clone();
        settings.validate_for_configuration(&meeting)?;
        settings.save(&shared.data.join("caption-settings.json"))?;
        let mut state = shared.state.lock();
        state.settings.captions = settings;
        shared.sync_translation_configuration_locked(&mut state);
        shared.publish_configuration_locked(&mut state);
        Ok(())
    }

    fn watch_captions(&self, enabled: bool) -> Result<bool> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let mut state = shared.state.lock();
        state.captions_watched = enabled;
        if enabled {
            shared.sync_translation_configuration_locked(&mut state);
        }
        Ok(enabled)
    }

    fn configure_chat(&self, request: ConfigureChat) -> Result<()> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let settings = shared.state.lock().settings.meeting.clone();
        shared.save_settings(settings.with_chat(request)?)?;
        Ok(())
    }

    fn summary_request(&self) -> Result<bool> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let meeting = {
            let state = shared.state.lock();
            state
                .meeting
                .as_ref()
                .map(|_| state.settings.meeting.clone())
        };
        if let Some(settings) = meeting {
            settings::validate_summary(&settings)?;
            return Err(ServiceError::not_implemented());
        }
        Ok(false)
    }

    fn chat_list(&self) -> Result<Value> {
        let _commands = self.shared.commands.lock();
        if self.shared.state.lock().meeting.is_none() {
            return Ok(json!({"meeting_id": null, "messages": []}));
        }
        Err(ServiceError::not_implemented())
    }

    fn chat_send(&self, _question: &Value) -> Result<Value> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let settings = {
            let state = shared.state.lock();
            if state.meeting.is_none() {
                return Err(ServiceError::request_failed("请先打开或开始会议"));
            }
            state.settings.meeting.clone()
        };
        settings::validate_chat(&settings)?;
        Err(ServiceError::not_implemented())
    }

    fn chat_compress(&self, meeting_id: &Value) -> Result<Value> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        let settings = {
            let state = shared.state.lock();
            check_meeting_id(&state, meeting_id)?;
            state.settings.meeting.clone()
        };
        settings::validate_chat(&settings)?;
        Err(ServiceError::not_implemented())
    }

    fn chat_context_reset(&self, meeting_id: &Value) -> Result<Value> {
        let shared = &self.shared;
        let _commands = shared.commands.lock();
        check_meeting_id(&shared.state.lock(), meeting_id)?;
        Err(ServiceError::not_implemented())
    }

    fn chat_cancel(&self, _request_id: &Value) -> Result<bool> {
        Ok(false)
    }

    fn agent_version(&self, connection: &Value, executable: &Value) -> Result<String> {
        settings::validate_agent(connection, executable)?;
        Err(ServiceError::not_implemented())
    }

    fn agent_catalog(
        &self,
        connection: &Value,
        executable: &Value,
        _include_models: &Value,
    ) -> Result<Value> {
        settings::validate_agent(connection, executable)?;
        Err(ServiceError::not_implemented())
    }

    fn note_call(&self, action: &str, params: &Map<String, Value>) -> Result<Value> {
        let _commands = self.shared.commands.lock();
        settings::bind_note_call(action, params)?;
        Err(ServiceError::not_implemented())
    }

    fn split_subtitle(&self, request: SubtitleSplit) -> Result<Vec<String>> {
        split_subtitle(&request)
    }

    fn close(&self) -> Result<()> {
        self.cancel_api_queries();
        let shared = &self.shared;
        let worker = {
            let mut commands = shared.commands.lock();
            let mut state = shared.state.lock();
            if state.closing {
                drop(commands);
                shared
                    .changed
                    .wait_while(&mut state, |state| state.closed.is_none());
                return state.closed.clone().expect("shutdown completed");
            }
            state.closing = true;
            Shared::cancel_idle_locked(&mut commands, &mut state);
            commands.worker.take()
        };
        let result = catch_unwind(AssertUnwindSafe(|| {
            let stop = self.stop(false);
            shared.model_manager.close();
            if let Some(worker) = worker {
                let _ = worker.join();
            }
            let mut commands = shared.commands.lock();
            let retire = shared.retire();
            let runtime = shared.close_runtime(&mut commands);
            stop.and(retire).and(runtime)
        }))
        .unwrap_or_else(|_| Err(ServiceError::request_failed("关闭桌面服务失败")));
        let mut state = shared.state.lock();
        state.closed = Some(result.clone());
        shared.changed.notify_all();
        result
    }

    fn redact(&self, message: &str) -> String {
        self.shared.redact(message)
    }
}

fn check_meeting_id(state: &State, meeting_id: &Value) -> Result<()> {
    if state
        .meeting
        .as_ref()
        .is_some_and(|meeting| Some(meeting.data.metadata.id.as_str()) == meeting_id.as_str())
    {
        Ok(())
    } else {
        Err(ServiceError::request_failed(
            "当前会议已切换，请重新打开上下文设置",
        ))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::models::test_support::Scratch;

    #[test]
    fn stale_source_completion_cannot_mutate_or_publish_for_a_new_session() {
        let root = Scratch::new();
        let service = DesktopService::new(
            DesktopServiceOptions {
                root: root.path().to_owned(),
                native_library: None,
                ort_library: root.path().join("missing-ort.dll"),
                device: None,
                capture: None,
            },
            None,
        )
        .unwrap();
        let shared = &service.shared;
        {
            let mut state = shared.state.lock();
            state.id = Some("new-session".into());
            state.source = "system".into();
            state.requested_source = Some("microphone".into());
            state.session = Some(Session {
                stop: Arc::default(),
                cancel: Arc::default(),
                runner: None,
                recording: None,
            });
        }
        shared.complete_source("old-session", "microphone", Ok("microphone".into()));
        shared.complete_source("new-session", "both", Ok("both".into()));
        {
            let state = shared.state.lock();
            assert_eq!(state.sequence, 0);
            assert_eq!(state.source, "system");
            assert_eq!(state.requested_source.as_deref(), Some("microphone"));
        }
        shared.complete_source("new-session", "microphone", Ok("microphone".into()));
        {
            let mut state = shared.state.lock();
            assert_eq!(state.sequence, 1);
            assert_eq!(state.source, "microphone");
            assert!(state.requested_source.is_none());
            state.session = None;
        }
        shared.complete_source("new-session", "microphone", Ok("system".into()));
        assert_eq!(shared.state.lock().sequence, 1);
    }

    #[test]
    fn capture_error_codes_change_only_for_the_frozen_source_branches() {
        for (internal, message) in [
            ("invalid_options", "音源必须为 system、microphone 或 both"),
            ("capture_unavailable", "当前没有正在采集的音频"),
            ("capture_unavailable", "当前采集器不支持切换音源"),
        ] {
            let error = switch_error(AsrError::new(internal, message));
            assert_eq!(error.code, "request_failed");
            assert_eq!(error.message, message);
        }
        for (internal, message) in [
            ("invalid_options", "other"),
            ("capture_unavailable", "录音已结束"),
            ("capture_source_failed", "切换音源失败：测试"),
            ("cancelled", "已取消切换音源。"),
        ] {
            let error = switch_error(AsrError::new(internal, message));
            assert_eq!(error.code, internal);
            assert_eq!(error.message, message);
        }
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use crate::e1_support::{
        FakeRuntime, LIMIT, NoHttp, historical_meeting, options, recording, request,
    };
    use crate::models::test_support::Scratch;

    fn historical_recording(root: &Path) -> PathBuf {
        let directory = historical_meeting(root, "测试录音");
        let recording = MeetingRecording::new(
            &directory,
            Arc::new(|_| panic!("recording fixture write failed")),
            None,
        );
        recording.append_pcm(&[0, 0]);
        recording.finish();
        directory
    }

    #[test]
    fn test_settings_cleanup_never_expands_the_confirmed_deletion_plan() {
        let root = Scratch::new();
        let older = historical_recording(root.path());
        thread::sleep(Duration::from_millis(20));
        let newer = historical_recording(root.path());
        let desktop = DesktopService::with_runtime(
            options(root.path()),
            None,
            Arc::new(NoHttp),
            None,
            LIMIT,
            Arc::new(FakeRuntime::default()),
        )
        .unwrap();
        desktop
            .configure_recording_retention("all", 10, None)
            .unwrap();
        let preview = desktop.preview_recording_retention("recent", 1).unwrap();
        assert_eq!(preview.deletion_count, 1);

        let (send, receive) = bounded(1);
        let fixture_root = root.path().to_owned();
        *desktop.shared.hooks.after_recording_settings_saved.lock() = Some(Box::new(move || {
            send.send(historical_recording(&fixture_root)).unwrap();
        }));
        desktop
            .configure_recording_retention("recent", 1, Some(&preview.token))
            .unwrap();

        let late = receive.recv_timeout(LIMIT).unwrap();
        assert!(!older.join("recording.wav").exists());
        assert!(newer.join("recording.wav").exists());
        assert!(late.join("recording.wav").exists());
        let store = MeetingStore::open(&older).unwrap();
        assert_eq!(store.entries(0, None).unwrap()[0].text, "原文");
    }

    #[test]
    fn panic_during_recording_finalization_releases_session_and_emits_error_then_finished() {
        let root = Scratch::new();
        let (send, events) = crossbeam_channel::unbounded();
        let desktop = DesktopService::with_runtime(
            options(root.path()),
            Some(Arc::new(move |event| {
                let _ = send.send(event);
            })),
            Arc::new(NoHttp),
            None,
            LIMIT,
            Arc::new(FakeRuntime::default()),
        )
        .unwrap();
        desktop.configure_schedule(5, false).unwrap();
        desktop
            .configure_recording_retention("all", 10, None)
            .unwrap();
        *desktop.shared.hooks.before_finish_recording.lock() = Some(|| {
            panic!("simulated recording finalization failure");
        });
        let id = desktop.start(request("meeting")).unwrap().session_id;
        recording(&desktop);
        desktop.stop(false).unwrap();
        assert!(desktop.wait(LIMIT));
        let snapshot = desktop.snapshot().unwrap();
        assert!(!snapshot.active);
        assert!(!snapshot.audio_source.switching);
        assert_eq!(snapshot.state, "error");
        let meeting = snapshot.meeting.unwrap();
        assert_eq!(meeting.metadata.status, "error");
        assert_eq!(
            fs::metadata(meeting.recording_path.unwrap()).unwrap().len(),
            56
        );
        let final_events: Vec<_> = events
            .try_iter()
            .filter(|event| event.session_id.as_deref() == Some(&id))
            .collect();
        let final_events = &final_events[final_events.len() - 3..];
        assert_eq!(final_events[0].name, "error");
        assert_eq!(final_events[0].payload, "转写收尾异常");
        assert_eq!(final_events[1].name, "state");
        assert_eq!(
            final_events[1].payload,
            json!({"state":"error","mode":"meeting","active":false})
        );
        assert_eq!(final_events[2].name, "finished");
        assert!(final_events[2].payload.is_null());

        desktop.start(request("captions")).unwrap();
        recording(&desktop);
        desktop.close().unwrap();
    }
}
