//! Application-owned model assembly and per-session audio capture.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lc_asr_core::{
    AsrError, AudioSource, Cancellation, StartupObserver, StartupState, StartupTimer,
    TranscriptionResult, WindowSegmenter,
};
use lc_asr_native::{NativeQwenEngine, NativeQwenOptions};
use lc_asr_pipeline::{FileProgressCallback, Recognizer, RecognizerOptions};
use lc_asr_segment::{EndpointOptions, ModelSegmenter};
#[cfg(windows)]
use lc_capture::{
    AudioHost, Backlog, CaptureStatus, Clock, ClosableCapture, Recording, RecordingBacklog,
    RecordingOptions, StoppableCapture, SwitchableCapture, TrackSpool,
};
use lc_capture::{Capture, Device, RecordingReceiver, SessionRunner, StopSignal};
use lc_endpoint_smart_turn::SmartTurnEndpoint;
use lc_vad_silero::SileroVADModel;
use parking_lot::Mutex;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

use crate::endpoint_assets::{ENDPOINT_CATALOG, EndpointValidator};
use crate::events::diagnostic;
use crate::native_assets::{NATIVE_CATALOG, NativeAsset, locate_native};
use crate::{InputSelection, ModelSettings, Result, ServiceError};

pub const GPU_THREADS: i32 = 4;

pub fn cpu_threads(logical_processors: Option<usize>) -> i32 {
    let count = logical_processors
        .filter(|count| *count != 0)
        .or_else(|| std::thread::available_parallelism().ok().map(usize::from));
    (count.unwrap_or(4) / 2).clamp(4, 8) as i32
}

/// Verification may inject a silent PCM capture and receive the same recording
/// sink used by WASAPI sessions.
pub type PcmCaptureFactory = dyn Fn(Option<Arc<dyn RecordingReceiver>>) -> lc_asr_core::Result<Arc<dyn Capture>>
    + Send
    + Sync;

/// Use the same audio decoder as the recognizer for silent PCM verification.
pub fn verification_decoder() -> impl lc_asr_core::FileDecoder {
    lc_asr_audio_file::AudioDecoder::default()
}

pub struct FileSession<'a> {
    pub path: &'a Path,
    pub input: &'a mut std::fs::File,
    pub cursor: lc_asr_pipeline::FileCursor,
    pub language: &'a str,
    pub context: &'a str,
    pub on_turn: Option<Arc<lc_asr_core::TurnObserver>>,
    pub context_filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
    pub stop: &'a StopSignal,
    pub progress: &'a StartupObserver<'a>,
    pub ready: &'a mut dyn FnMut() -> Result<()>,
    pub on_segment: &'a mut FileProgressCallback<'a>,
}

/// The desktop service serializes model ownership changes with session starts.
pub trait Runtime: Send + Sync {
    /// Check local prerequisites before creating a meeting or retiring the previous view.
    fn preflight(&self) -> Result<()> {
        Ok(())
    }
    fn devices(&self) -> Result<Vec<Device>>;
    fn runner(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
    ) -> Result<Arc<SessionRunner>>;
    fn runner_with_filter(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
        _filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
    ) -> Result<Arc<SessionRunner>> {
        self.runner(selection, recording, progress)
    }
    fn runner_with_windows(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
        filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
        _contexts: Option<Arc<lc_asr_pipeline::WindowContexts>>,
    ) -> Result<Arc<SessionRunner>> {
        self.runner_with_filter(selection, recording, progress, filter)
    }
    fn runner_with_plans(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
        filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
        plans: Option<Arc<lc_asr_pipeline::WindowPlans>>,
    ) -> Result<Arc<SessionRunner>> {
        self.runner_with_windows(
            selection,
            recording,
            progress,
            filter,
            plans.map(lc_asr_pipeline::WindowPlan::without_conditions),
        )
    }
    fn transcribe_file(&self, session: FileSession<'_>) -> Result<Option<TranscriptionResult>>;
    fn transcribe_file_with_windows(
        &self,
        session: FileSession<'_>,
        _contexts: Option<Arc<lc_asr_pipeline::WindowContexts>>,
    ) -> Result<Option<TranscriptionResult>> {
        self.transcribe_file(session)
    }
    fn transcribe_file_with_plans(
        &self,
        session: FileSession<'_>,
        plans: Option<Arc<lc_asr_pipeline::WindowPlans>>,
    ) -> Result<Option<TranscriptionResult>> {
        self.transcribe_file_with_windows(
            session,
            plans.map(lc_asr_pipeline::WindowPlan::without_conditions),
        )
    }
    fn set_progress(&self, _observer: Option<Arc<StartupObserver<'static>>>) {}
    fn configure_models(&self, settings: ModelSettings) -> Result<()>;
    fn close(&self) -> Result<()>;
}

pub struct DesktopRuntime {
    root: PathBuf,
    library_path: PathBuf,
    validator: Arc<EndpointValidator>,
    models: Arc<Mutex<Models>>,
    progress: Arc<Mutex<Option<Arc<StartupObserver<'static>>>>>,
    capture: Option<Arc<PcmCaptureFactory>>,
    cpu_threads: i32,
}

struct Models {
    settings: ModelSettings,
    recognizer: Option<Arc<Recognizer>>,
    vad: Option<SileroVADModel>,
    endpoint: Option<Arc<SmartTurnEndpoint>>,
    #[cfg(test)]
    factories: Option<tests::Factories>,
}

impl Models {
    fn close(&mut self) -> Result<()> {
        let result = self
            .recognizer
            .take()
            .map_or(Ok(()), |recognizer| recognizer.close());
        self.vad = None;
        self.endpoint = None;
        Ok(result?)
    }
}

impl DesktopRuntime {
    pub fn new(
        root: PathBuf,
        library_path: Option<PathBuf>,
        validator: Arc<EndpointValidator>,
        settings: ModelSettings,
        capture: Option<Arc<PcmCaptureFactory>>,
    ) -> Result<Self> {
        let executable = std::env::current_exe().ok();
        let library_path = resolve_library(&root, executable.as_deref(), library_path)?;
        Ok(Self {
            root,
            library_path,
            validator,
            models: Arc::new(Mutex::new(Models {
                settings,
                recognizer: None,
                vad: None,
                endpoint: None,
                #[cfg(test)]
                factories: None,
            })),
            progress: Arc::default(),
            capture,
            cpu_threads: cpu_threads(None),
        })
    }

    pub fn library_path(&self) -> &Path {
        &self.library_path
    }

    fn recognizer(&self, observer: &StartupObserver<'_>) -> Result<Arc<Recognizer>> {
        StartupTimer::new(Some(observer))
            .phase("recognizer_import", || Ok::<_, ServiceError>(()))?;
        let mut models = self.models.lock();
        if let Some(recognizer) = &models.recognizer {
            return Ok(recognizer.clone());
        }
        let settings = &models.settings;
        let asset = NATIVE_CATALOG
            .iter()
            .find(|asset| asset.id == settings.selected_model)
            .ok_or_else(|| ServiceError::request_failed("未知模型"))?;
        let directory = settings.storage(&self.root);
        let location = settings.model_file.as_deref().unwrap_or(&directory);
        let model_path = || {
            locate_native(asset, location).ok_or_else(|| {
                ServiceError::request_failed("请先下载识别模型，或选择兼容的 GGUF 文件。")
            })
        };
        #[cfg(test)]
        let path = if models.factories.is_some() {
            location.join("fixture.gguf")
        } else {
            model_path()?
        };
        #[cfg(not(test))]
        let path = model_path()?;
        let options = self.native_options(asset, path, &settings.device);
        let progress = self.progress.clone();
        let forward = Arc::new(move |event| {
            let observer = progress.lock().clone();
            if let Some(observer) = observer {
                observer(event);
            }
        });
        let open = |options| -> Result<Arc<dyn lc_asr_core::RecognitionEngine>> {
            Ok(Arc::new(NativeQwenEngine::with_progress(options, forward)?))
        };
        #[cfg(test)]
        let engine = match &models.factories {
            Some(factories) => (factories.engine)(options),
            None => open(options)?,
        };
        #[cfg(not(test))]
        let engine = open(options)?;
        let recognizer = Arc::new(Recognizer::new(engine, None, RecognizerOptions::default())?);
        models.recognizer = Some(recognizer.clone());
        Ok(recognizer)
    }

    fn native_options(
        &self,
        asset: &NativeAsset,
        path: PathBuf,
        device: &str,
    ) -> NativeQwenOptions {
        let mut options = NativeQwenOptions::new(path, &self.library_path);
        options.model_id = format!("Qwen/Qwen3-ASR-{}", asset.model_size);
        options.device = device.into();
        options.threads = if device == "cpu" {
            self.cpu_threads
        } else {
            GPU_THREADS
        };
        diagnostic(
            "INFO",
            "runtime",
            format_args!(
                "recognizer model={} device={} threads={} logical_processors={}",
                asset.id,
                options.device,
                options.threads,
                std::thread::available_parallelism().map_or(0, usize::from),
            ),
        );
        options
    }
}

impl Runtime for DesktopRuntime {
    fn preflight(&self) -> Result<()> {
        let models = self.models.lock();
        #[cfg(test)]
        if models.factories.is_some() {
            return Ok(());
        }
        let settings = &models.settings;
        let storage = settings.storage(&self.root);
        let asset = NATIVE_CATALOG
            .iter()
            .find(|a| a.id == settings.selected_model)
            .ok_or_else(|| ServiceError::request_failed("请选择识别模型。"))?;
        if models.recognizer.is_none()
            && locate_native(asset, settings.model_file.as_deref().unwrap_or(&storage)).is_none()
        {
            return Err(ServiceError::request_failed(
                "请先下载识别模型，或选择兼容的 GGUF 文件。",
            ));
        }
        for asset in ENDPOINT_CATALOG {
            let path = storage.join("endpoint").join(asset.filename);
            if !self.validator.validate_endpoint(asset, &path)? {
                return Err(ServiceError::request_failed(
                    "分段模型不完整，请在模型管理中补充下载。",
                ));
            }
        }
        Ok(())
    }

    fn devices(&self) -> Result<Vec<Device>> {
        #[cfg(windows)]
        return Ok(lc_capture::list_devices(&lc_capture_wasapi::WasapiHost)?);
        #[cfg(not(windows))]
        Err(no_wasapi().into())
    }

    fn runner(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
    ) -> Result<Arc<SessionRunner>> {
        self.runner_with_filter(selection, recording, progress, None)
    }

    fn runner_with_filter(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
        filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
    ) -> Result<Arc<SessionRunner>> {
        self.runner_with_windows(selection, recording, progress, filter, None)
    }

    fn runner_with_windows(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
        filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
        contexts: Option<Arc<lc_asr_pipeline::WindowContexts>>,
    ) -> Result<Arc<SessionRunner>> {
        self.runner_with_plans(
            selection,
            recording,
            progress,
            filter,
            contexts.map(lc_asr_pipeline::WindowPlan::unconditional),
        )
    }

    fn runner_with_plans(
        &self,
        selection: InputSelection,
        recording: Option<Arc<dyn RecordingReceiver>>,
        progress: &StartupObserver<'_>,
        filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
        plans: Option<Arc<lc_asr_pipeline::WindowPlans>>,
    ) -> Result<Arc<SessionRunner>> {
        StartupTimer::new(Some(progress)).phase("capture_import", || Ok::<_, ServiceError>(()))?;
        let recognizer = self.recognizer(progress)?.for_plans(filter, plans);
        let models = self.models.clone();
        let validator = self.validator.clone();
        let storage = models.lock().settings.storage(&self.root);
        let capture = self.capture.clone();
        Ok(Arc::new(SessionRunner::new_with_startup_observer(
            recognizer,
            move |observer| {
                let mut models = models.lock();
                segmenter(&mut models, &storage, &validator, observer)
            },
            move |_| match &capture {
                Some(factory) => factory(recording.clone()),
                None => wasapi_capture(&selection, recording.clone()),
            },
        )))
    }

    fn transcribe_file(&self, session: FileSession<'_>) -> Result<Option<TranscriptionResult>> {
        self.transcribe_file_with_windows(session, None)
    }

    fn transcribe_file_with_windows(
        &self,
        session: FileSession<'_>,
        contexts: Option<Arc<lc_asr_pipeline::WindowContexts>>,
    ) -> Result<Option<TranscriptionResult>> {
        self.transcribe_file_with_plans(
            session,
            contexts.map(lc_asr_pipeline::WindowPlan::unconditional),
        )
    }

    fn transcribe_file_with_plans(
        &self,
        session: FileSession<'_>,
        plans: Option<Arc<lc_asr_pipeline::WindowPlans>>,
    ) -> Result<Option<TranscriptionResult>> {
        let recognizer = self
            .recognizer(session.progress)?
            .for_plans(session.context_filter, plans);
        recognizer.prepare(Some(session.progress))?;
        if session.stop.is_set() {
            return Ok(None);
        }
        (session.ready)()?;
        if session.stop.is_set() {
            return Ok(None);
        }
        Ok(Some(recognizer.transcribe_file_turns(
            AudioSource::Reader(session.input),
            Some(session.language),
            session.context,
            Some(session.on_segment),
            Some(session.stop),
            None,
            session.cursor,
            session.on_turn.as_deref(),
        )?))
    }

    fn set_progress(&self, observer: Option<Arc<StartupObserver<'static>>>) {
        *self.progress.lock() = observer;
    }

    fn configure_models(&self, settings: ModelSettings) -> Result<()> {
        let mut models = self.models.lock();
        if settings != models.settings {
            let result = models.close();
            models.settings = settings;
            result?;
        }
        Ok(())
    }

    fn close(&self) -> Result<()> {
        self.models.lock().close()
    }
}

fn resolve_library(
    root: &Path,
    executable: Option<&Path>,
    explicit: Option<PathBuf>,
) -> Result<PathBuf> {
    let path = explicit.unwrap_or_else(|| {
        let directory = executable.and_then(Path::parent);
        directory
            .into_iter()
            .chain(directory.and_then(Path::parent))
            .map(|directory| directory.join("native").join("crispasr.dll"))
            .find(|path| path.is_file())
            .unwrap_or_else(|| {
                root.join("runtime")
                    .join("native")
                    .join("win-x64")
                    .join("crispasr.dll")
            })
    });
    std::path::absolute(path)
        .map_err(|_| ServiceError::new("native_library_missing", "找不到原生识别运行库。"))
}

fn segmenter(
    models: &mut Models,
    storage: &Path,
    validator: &EndpointValidator,
    observer: Option<&StartupObserver<'_>>,
) -> lc_asr_core::Result<Box<dyn WindowSegmenter>> {
    let timer = StartupTimer::new(observer);
    timer.phase("endpoint_import", || Ok::<_, AsrError>(()))?;
    let directory = storage.join("endpoint");
    if models.vad.is_none() {
        models.vad = Some(timer.phase("vad_prepare", || {
            let path = directory.join(ENDPOINT_CATALOG[0].filename);
            let open = || SileroVADModel::from_path(&path, validator.ort_library());
            #[cfg(test)]
            let model = models
                .factories
                .as_ref()
                .map_or_else(open, |factories| Ok((factories.vad)()))?;
            #[cfg(not(test))]
            let model = open()?;
            model.prepare()?;
            Ok::<_, AsrError>(model)
        })?);
    } else {
        timer.emit("vad_prepare", StartupState::Reused, 0.0);
    }
    if models.endpoint.is_none() {
        models.endpoint = Some(Arc::new(timer.phase("endpoint_prepare", || {
            let path = directory.join(ENDPOINT_CATALOG[1].filename);
            let open = || SmartTurnEndpoint::from_path(&path, validator.ort_library());
            #[cfg(test)]
            let model = models
                .factories
                .as_ref()
                .map_or_else(open, |factories| Ok((factories.endpoint)()))?;
            #[cfg(not(test))]
            let model = open()?;
            model.prepare()?;
            Ok::<_, AsrError>(model)
        })?));
    } else {
        timer.emit("endpoint_prepare", StartupState::Reused, 0.0);
    }
    Ok(Box::new(ModelSegmenter::new(
        Box::new(models.vad.as_ref().expect("prepared VAD").create_detector()),
        models.endpoint.as_ref().expect("prepared endpoint").clone(),
        EndpointOptions::default(),
    )?))
}

#[cfg(windows)]
fn wasapi_capture(
    selection: &InputSelection,
    recording: Option<Arc<dyn RecordingReceiver>>,
) -> lc_asr_core::Result<Arc<dyn Capture>> {
    use lc_capture_wasapi::{PerformanceCounterClock, WasapiHost};

    let clock = PerformanceCounterClock::new()
        .map_err(|error| AsrError::new("capture_unavailable", format!("录音启动失败：{error}")))?;
    Ok(Arc::new(recording_capture(
        selection,
        recording,
        Arc::new(WasapiHost),
        Arc::new(clock),
    )?))
}

#[cfg(windows)]
fn recording_capture(
    selection: &InputSelection,
    recording: Option<Arc<dyn RecordingReceiver>>,
    host: Arc<dyn AudioHost>,
    clock: Arc<dyn Clock>,
) -> lc_asr_core::Result<WasapiCapture> {
    let spool: Arc<dyn Backlog> = Arc::new(TrackSpool::default());
    let backlog = match recording {
        Some(recording) => Arc::new(RecordingBacklog::new(spool, recording)),
        None => spool,
    };
    let capture = Recording::new(
        host,
        clock,
        &selection.source,
        RecordingOptions {
            microphone_id: selection.microphone_id.clone().filter(|id| !id.is_empty()),
            system_id: selection.system_id.clone().filter(|id| !id.is_empty()),
            buffer_seconds: 90.0,
            backlog: Some(backlog),
            ..RecordingOptions::default()
        },
    )?;
    Ok(WasapiCapture {
        capture,
        needs_stop: AtomicBool::new(false),
    })
}

#[cfg(windows)]
struct WasapiCapture {
    capture: Recording,
    needs_stop: AtomicBool,
}

#[cfg(windows)]
impl Capture for WasapiCapture {
    fn has_tracks(&self) -> bool {
        true
    }
    fn track_window(&self, start: f64, end: f64) -> lc_asr_core::Result<[Vec<f32>; 2]> {
        self.capture.track_window(start, end)
    }
    fn observe_sources(&self, timeline: Arc<lc_capture::SourceTimeline>) {
        self.capture.observe_sources(timeline);
    }

    fn continuity(&self) -> [lc_capture::ContinuityStats; 2] {
        self.capture.continuity()
    }

    fn warnings(&self) -> Vec<String> {
        self.capture.warnings()
    }

    fn backlog_end(&self) -> f64 {
        self.capture.backlog_end()
    }

    fn consumed_through(&self, seconds: f64) {
        self.capture.consumed_through(seconds);
    }

    fn interruption(&self) -> Option<AsrError> {
        self.capture.interruption()
    }

    fn start(&self) -> lc_asr_core::Result<()> {
        self.needs_stop.store(true, Ordering::Release);
        let result = self.capture.start();
        if result
            .as_ref()
            .is_err_and(|error| error.code == "capture_busy")
        {
            self.needs_stop.store(false, Ordering::Release);
        }
        result
    }

    fn status(&self) -> CaptureStatus {
        self.capture.status()
    }

    fn heartbeat(&self) {
        self.capture.heartbeat();
    }

    fn window(&self, start: f64, end: f64) -> lc_asr_core::Result<lc_asr_core::AudioData> {
        self.capture.window(start, end)
    }

    fn stop(&self) -> lc_asr_core::Result<()> {
        // Device ownership was rejected before spawning an owner. There is no
        // done signal to wait for, and cleanup must preserve capture_busy.
        if !self.needs_stop.load(Ordering::Acquire) {
            return Ok(());
        }
        self.capture.stop().map(drop)
    }

    fn as_switchable(&self) -> Option<&dyn SwitchableCapture> {
        Some(&self.capture)
    }

    fn as_stoppable(&self) -> Option<&dyn StoppableCapture> {
        Some(&self.capture)
    }

    fn as_closable(&self) -> Option<&dyn ClosableCapture> {
        Some(&self.capture)
    }
}

#[cfg(not(windows))]
fn wasapi_capture(
    _selection: &InputSelection,
    _recording: Option<Arc<dyn RecordingReceiver>>,
) -> lc_asr_core::Result<Arc<dyn Capture>> {
    Err(no_wasapi())
}

#[cfg(not(windows))]
fn no_wasapi() -> AsrError {
    AsrError::new(
        "capture_unavailable",
        "当前本地录音后端仅支持 Windows WASAPI。",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::test_support::Scratch;
    use std::fs;
    use std::sync::Weak;
    #[cfg(not(windows))]
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    use crate::e1_support::{LIMIT, NoHttp, end, options, recording, request, until};
    use crate::{ConfigureModels, DesktopService, ServiceFacade};
    use lc_asr_core::{AudioData, EngineStatus, Recognition, RecognitionEngine};
    use lc_capture::CaptureState;
    #[cfg(not(windows))]
    use lc_capture::CaptureStatus;
    use lc_ort::{InferenceSession, Tensor};

    pub(super) struct Factories {
        pub(super) engine:
            Box<dyn Fn(NativeQwenOptions) -> Arc<dyn RecognitionEngine> + Send + Sync>,
        pub(super) vad: Box<dyn Fn() -> SileroVADModel + Send + Sync>,
        pub(super) endpoint: Box<dyn Fn() -> SmartTurnEndpoint + Send + Sync>,
    }

    #[derive(Default)]
    struct ModelsOpened {
        options: Mutex<Vec<(String, i32)>>,
        closes: Arc<AtomicUsize>,
        vad: Mutex<Weak<OnnxFixture>>,
        endpoint: Mutex<Weak<OnnxFixture>>,
    }

    struct Engine(Arc<AtomicUsize>);

    impl RecognitionEngine for Engine {
        fn status(&self) -> EngineStatus {
            EngineStatus::new("fixture")
        }
        fn load(&self) -> lc_asr_core::Result<()> {
            Ok(())
        }
        fn warmup(&self) -> lc_asr_core::Result<()> {
            Ok(())
        }
        fn recognize(
            &self,
            _: &AudioData,
            _: Option<&str>,
            _: &str,
        ) -> lc_asr_core::Result<Recognition> {
            unreachable!("silent capture has no frames")
        }
        fn close(&self) -> lc_asr_core::Result<()> {
            self.0.fetch_add(1, SeqCst);
            Ok(())
        }
    }

    struct OnnxFixture;

    impl InferenceSession for OnnxFixture {
        fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> lc_asr_core::Result<Vec<Vec<f32>>> {
            match inputs[0].0 {
                "input" => Ok(vec![vec![0.0], vec![0.0; 256]]),
                "input_features" => Ok(vec![vec![0.0]]),
                _ => unreachable!("unexpected endpoint input"),
            }
        }

        fn providers(&self) -> &[&str] {
            &[lc_ort::CPU_PROVIDER]
        }
    }

    #[derive(Default)]
    struct SilentCapture(AtomicBool);

    impl Capture for SilentCapture {
        fn start(&self) -> lc_asr_core::Result<()> {
            Ok(())
        }
        fn stop(&self) -> lc_asr_core::Result<()> {
            self.0.store(true, SeqCst);
            Ok(())
        }
        fn heartbeat(&self) {}
        fn status(&self) -> CaptureStatus {
            let state = if self.0.load(SeqCst) {
                CaptureState::Stopped
            } else {
                CaptureState::Recording
            };
            CaptureStatus::new(state, 0.0)
        }
        fn window(&self, _: f64, _: f64) -> lc_asr_core::Result<AudioData> {
            unreachable!("silent capture has no frames")
        }
    }

    fn runtime_fixture(root: &Path) -> (Arc<DesktopRuntime>, Arc<ModelsOpened>, Arc<AtomicUsize>) {
        let opened = Arc::new(ModelsOpened::default());
        let captures = Arc::new(AtomicUsize::new(0));
        let runtime = Arc::new(
            DesktopRuntime::new(
                root.into(),
                None,
                Arc::new(EndpointValidator::new(root.join("unused-ort.dll"))),
                ModelSettings::default(),
                Some(Arc::new({
                    let captures = captures.clone();
                    move |_| {
                        captures.fetch_add(1, SeqCst);
                        Ok(Arc::new(SilentCapture::default()))
                    }
                })),
            )
            .unwrap(),
        );
        runtime.models.lock().factories = Some(Factories {
            engine: Box::new({
                let opened = opened.clone();
                move |options| {
                    opened
                        .options
                        .lock()
                        .push((options.device, options.threads));
                    Arc::new(Engine(opened.closes.clone()))
                }
            }),
            vad: Box::new({
                let opened = opened.clone();
                move || {
                    let model = Arc::new(OnnxFixture);
                    *opened.vad.lock() = Arc::downgrade(&model);
                    SileroVADModel::new(model)
                }
            }),
            endpoint: Box::new({
                let opened = opened.clone();
                move || {
                    let model = Arc::new(OnnxFixture);
                    *opened.endpoint.lock() = Arc::downgrade(&model);
                    SmartTurnEndpoint::new(model)
                }
            }),
        });
        (runtime, opened, captures)
    }

    #[test]
    fn test_native_runtime_releases_models_on_switch_and_service_shutdown() {
        let root = Scratch::new();
        let (runtime, opened, captures) = runtime_fixture(root.path());
        let service = DesktopService::with_runtime(
            options(root.path()),
            None,
            Arc::new(NoHttp),
            None,
            LIMIT,
            runtime.clone(),
        )
        .unwrap();

        let runner = runtime
            .runner(InputSelection::default(), None, &|_| {})
            .unwrap();
        assert_eq!(captures.load(SeqCst), 0);
        assert!(opened.vad.lock().upgrade().is_none());
        assert!(opened.endpoint.lock().upgrade().is_none());
        drop(runner);

        service.start(request("captions")).unwrap();
        recording(&service);
        end(&service, false);
        assert_eq!(captures.load(SeqCst), 1);
        assert!(opened.vad.lock().upgrade().is_some());
        assert!(opened.endpoint.lock().upgrade().is_some());
        let models = |device: &str| ConfigureModels {
            selected_model: "qwen-0.6b".into(),
            source: "huggingface".into(),
            directory: None,
            model_file: None,
            device: Some(device.into()),
        };
        service.configure_models(models("vulkan")).unwrap();
        assert_eq!(opened.closes.load(SeqCst), 0);
        service.configure_models(models("cpu")).unwrap();
        assert_eq!(opened.closes.load(SeqCst), 1);
        assert!(opened.vad.lock().upgrade().is_none());
        assert!(opened.endpoint.lock().upgrade().is_none());

        service.start(request("captions")).unwrap();
        recording(&service);
        service.close().unwrap();
        service.close().unwrap();
        assert_eq!(opened.closes.load(SeqCst), 2);
        assert_eq!(
            *opened.options.lock(),
            [
                ("vulkan".into(), GPU_THREADS),
                ("cpu".into(), runtime.cpu_threads)
            ]
        );
        assert!(opened.vad.lock().upgrade().is_none());
        assert!(opened.endpoint.lock().upgrade().is_none());
    }

    #[test]
    fn test_switch_then_idle_unloads_new_model_and_keeps_device() {
        let root = Scratch::new();
        let (runtime, opened, _) = runtime_fixture(root.path());
        let service = DesktopService::with_runtime(
            options(root.path()),
            None,
            Arc::new(NoHttp),
            None,
            Duration::from_millis(25),
            runtime.clone(),
        )
        .unwrap();
        service
            .configure_models(ConfigureModels {
                selected_model: "qwen-1.7b".into(),
                source: "huggingface".into(),
                directory: None,
                model_file: None,
                device: Some("cpu".into()),
            })
            .unwrap();
        for count in 1..=2 {
            service.start(request("captions")).unwrap();
            recording(&service);
            assert!(opened.vad.lock().upgrade().is_some());
            assert!(opened.endpoint.lock().upgrade().is_some());
            end(&service, false);
            until(|| {
                opened.closes.load(SeqCst) == count
                    && opened.vad.lock().upgrade().is_none()
                    && opened.endpoint.lock().upgrade().is_none()
            });
            assert_eq!(service.model_inventory().unwrap().settings.device, "cpu");
            assert_eq!(runtime.models.lock().settings.selected_model, "qwen-1.7b");
        }
        service.close().unwrap();
        assert_eq!(
            *opened.options.lock(),
            vec![("cpu".to_owned(), runtime.cpu_threads); 2]
        );
        assert_eq!(opened.closes.load(SeqCst), 2);
    }

    #[test]
    fn native_dll_location_prioritizes_explicit_then_bundled_then_development() {
        let root = Scratch::new();
        let executable = root.path().join("installed/backend/yanchuan-backend.exe");
        let bundled = root.path().join("installed/native/crispasr.dll");
        let explicit = root.path().join("explicit.dll");
        fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        fs::write(&bundled, b"fixture").unwrap();
        assert_eq!(
            resolve_library(root.path(), Some(&executable), Some(explicit.clone())).unwrap(),
            explicit
        );
        assert_eq!(
            resolve_library(root.path(), Some(&executable), None).unwrap(),
            bundled
        );
        assert_eq!(
            resolve_library(root.path(), None, None).unwrap(),
            root.path().join("runtime/native/win-x64/crispasr.dll")
        );
    }

    #[test]
    fn test_recognizer_gets_cpu_threads_and_logs_its_setup() {
        const CHILD: &str = "LC_EFIX_RUNTIME_LOG";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::tests::test_recognizer_gets_cpu_threads_and_logs_its_setup",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success());
            let log = String::from_utf8(output.stderr).unwrap();
            for (device, threads) in [("cpu", 7), ("vulkan", 4), ("Vulkan2", 4)] {
                assert!(log.contains(&format!(
                    "INFO livecaptions_service.runtime: recognizer model=qwen-1.7b device={device} threads={threads} logical_processors="
                )));
            }
            return;
        }
        let root = Scratch::new();
        let mut runtime = DesktopRuntime::new(
            root.path().to_owned(),
            None,
            Arc::new(EndpointValidator::new(root.path().join("onnxruntime.dll"))),
            ModelSettings::default(),
            None,
        )
        .unwrap();
        runtime.cpu_threads = 7;
        for (device, threads) in [("cpu", 7), ("vulkan", 4), ("Vulkan2", 4)] {
            let options = runtime.native_options(
                &NATIVE_CATALOG[1],
                root.path().join("synthetic.gguf"),
                device,
            );
            assert_eq!(options.threads, threads);
            assert_eq!(options.device, device);
            assert_eq!(options.model_id, "Qwen/Qwen3-ASR-1.7B");
            assert_eq!(options.precision, "q8_0");
        }
    }

    #[cfg(windows)]
    #[test]
    fn default_native_library_uses_components_with_a_verbatim_root() {
        let root = Scratch::new();
        let verbatim = root.path().canonicalize().unwrap();
        let expected = verbatim
            .join("runtime")
            .join("native")
            .join("win-x64")
            .join("crispasr.dll");
        fs::create_dir_all(expected.parent().unwrap()).unwrap();
        fs::write(&expected, b"fixture").unwrap();
        let runtime = DesktopRuntime::new(
            verbatim,
            None,
            Arc::new(EndpointValidator::new(root.path().join("missing-ort.dll"))),
            ModelSettings::default(),
            None,
        )
        .unwrap();
        assert_eq!(runtime.library_path(), expected);
        assert!(runtime.library_path().is_file());
    }

    #[test]
    fn endpoint_failure_checks_file_before_loading_ort() {
        let root = Scratch::new();
        let validator = EndpointValidator::new(root.path().join("nonexistent-ort.dll"));
        let mut models = Models {
            settings: ModelSettings::default(),
            recognizer: None,
            vad: None,
            endpoint: None,
            factories: None,
        };
        let events = Mutex::new(Vec::new());
        let observer = |event| events.lock().push(event);
        let error = segmenter(&mut models, root.path(), &validator, Some(&observer))
            .err()
            .unwrap();
        assert_eq!(error.code, "endpoint_model_missing");
        assert_eq!(
            error.message,
            format!(
                "检测模型不存在：{}",
                root.path()
                    .join("endpoint")
                    .join("silero_vad.onnx")
                    .display()
            )
        );
        assert_eq!(events.lock().last().unwrap().stage, "vad_prepare");
        assert_eq!(events.lock().last().unwrap().state, StartupState::Failed);

        fs::create_dir(root.path().join("endpoint")).unwrap();
        fs::write(
            root.path().join("endpoint").join("silero_vad.onnx"),
            b"broken",
        )
        .unwrap();
        let error = segmenter(&mut models, root.path(), &validator, Some(&observer))
            .err()
            .unwrap();
        assert_eq!(error.code, "dependency_missing");
        assert_eq!(error.message, "请安装 livecaptions-asr[endpoint]。");
    }

    #[cfg(windows)]
    mod wasapi {
        use super::*;
        use lc_capture::{AudioInput, DeviceKind, InputCallback, InputEvent};
        use std::io;
        use std::sync::atomic::AtomicU64;
        use std::time::{Duration, Instant};

        static CAPTURE_OWNER: Mutex<()> = Mutex::new(());

        #[derive(Default)]
        struct Host {
            callback: Mutex<Option<InputCallback>>,
        }

        struct Input;

        impl AudioInput for Input {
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

        impl AudioHost for Host {
            fn devices(&self) -> io::Result<Vec<Device>> {
                Ok(vec![Device {
                    id: "default-system".into(),
                    name: "系统声音".into(),
                    kind: DeviceKind::System,
                    default: true,
                    sample_rate: 16_000,
                    channels: 1,
                }])
            }
            fn open_input(
                &self,
                device: &Device,
                channels: u16,
                rate: u32,
                _: usize,
                callback: InputCallback,
            ) -> io::Result<Box<dyn AudioInput>> {
                assert_eq!(device.id, "default-system");
                assert_eq!(channels, 1);
                assert_eq!(rate, 16_000);
                *self.callback.lock() = Some(callback);
                Ok(Box::new(Input))
            }
        }

        #[derive(Default)]
        struct ManualClock(AtomicU64);

        impl Clock for ManualClock {
            fn now(&self) -> f64 {
                self.0.load(Ordering::SeqCst) as f64 / 1_000.0
            }
        }

        #[test]
        fn test_live_capture_keeps_its_backlog_in_a_temporary_spool() {
            let _owner = CAPTURE_OWNER.lock();
            let host = Arc::new(Host::default());
            let clock = Arc::new(ManualClock::default());
            let capture = recording_capture(
                &InputSelection {
                    system_id: Some(String::new()),
                    ..InputSelection::default()
                },
                None,
                host.clone(),
                clock.clone(),
            )
            .unwrap();
            capture.start().unwrap();
            assert_eq!(capture.status().buffer_seconds, Some(90.0));
            assert!(!capture.status().saved_audio);
            clock.0.store(100, Ordering::SeqCst);
            let callback = host.callback.lock().clone().unwrap();
            callback(InputEvent::Pcm {
                interleaved: &[0.25; 1_600],
                frames: 1_600,
                channels: 1,
                flags: 0,
            });
            capture.capture.flush_to(3.0).unwrap();
            clock.0.store(91_000, Ordering::SeqCst);
            capture.heartbeat();
            let [mic, system] = capture.track_window(0., 0.1).unwrap();
            assert_eq!((mic.len(), system.len()), (1600, 1600));
            assert!(
                mic.iter()
                    .zip(&system)
                    .all(|(a, b)| (*a + *b - 0.25).abs() < 0.001 && a * b == 0.)
            );
            let backlog = capture.window(0.0, 0.1).unwrap();
            assert_eq!(backlog.samples().len(), 1_600);
            assert!(
                backlog
                    .samples()
                    .iter()
                    .all(|sample| (*sample - 0.25).abs() < 0.001)
            );
            capture.stop().unwrap();
            capture.capture.close().unwrap();
        }

        #[test]
        fn session_adapter_forwards_start_and_repeated_gap_counts() {
            use lc_capture::ContinuityEvent::{Anomaly, StartDiscontinuity};
            let _owner = CAPTURE_OWNER.lock();
            let host = Arc::new(Host::default());
            let capture = recording_capture(
                &InputSelection::default(),
                None,
                host.clone(),
                Arc::new(ManualClock::default()),
            )
            .unwrap();
            let session: &dyn Capture = &capture;
            session.start().unwrap();
            let callback = host.callback.lock().clone().unwrap();
            callback(InputEvent::Continuity(StartDiscontinuity));
            assert!(session.warnings().is_empty());
            assert_eq!(session.continuity()[1].starts, 1);
            for _ in 0..2 {
                callback(InputEvent::Continuity(Anomaly {
                    missing_frames: Some(160),
                    timestamp_error: false,
                }));
            }
            session.stop().unwrap();
            let [mic, system] = session.continuity();
            assert_eq!(mic, Default::default());
            assert_eq!(
                (system.starts, system.anomalies, system.missing_frames),
                (1, 2, 320)
            );
            assert_eq!(system.missing_seconds, 0.02);
            let warnings = session.warnings();
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("2 次"));
            assert!(warnings[0].contains("20.00 毫秒"));
            capture.capture.close().unwrap();
        }

        #[test]
        fn busy_capture_keeps_start_error_without_waiting_for_a_nonexistent_owner() {
            let _owner = CAPTURE_OWNER.lock();
            let make_capture = || {
                recording_capture(
                    &InputSelection::default(),
                    None,
                    Arc::new(Host::default()),
                    Arc::new(ManualClock::default()),
                )
                .unwrap()
            };
            let owner = make_capture();
            owner.start().unwrap();
            let contender = make_capture();
            let error = contender.start().unwrap_err();
            assert_eq!(error.code, "capture_busy");
            assert_eq!(error.message, "上一段录音的音频设备仍在释放，请稍后再试。");
            let started = Instant::now();
            contender.stop().unwrap();
            assert!(started.elapsed() < Duration::from_secs(1));
            owner.stop().unwrap();
        }
    }
}
