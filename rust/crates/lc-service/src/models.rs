//! Model settings, inventory, and ownership of one cancellable download worker.

use std::fs;
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lc_asr_native::NativeQwenOptions;
use lc_meetings::http_transport::{
    Headers, HttpCancellation, HttpCancellationScope, HttpClient, HttpRequest, HttpResponse,
    RedirectPolicy, USER_AGENT,
};
use lc_pycompat::JsonOptions;
use parking_lot::Mutex;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value};

use crate::config::{deserialize_settings, read_settings, write_settings};
use crate::endpoint_assets::{
    ENDPOINT_CATALOG, EndpointAsset, EndpointValidator, download_endpoint_asset,
    local_endpoint_asset,
};
use crate::native_assets::{
    NATIVE_CATALOG, NativeAsset, RUNTIME, compatible_native, download_native_asset,
    locate_native_with,
};
use crate::{ConfigureModels, Result, ServiceError};

const SOURCE: &str = "huggingface";
pub(crate) const CONFLICT: &str = "该目录中存在不兼容的同名文件，请另选目录。";
const PREPARING: &str = "正在准备下载";
const FAILED: &str = "模型下载失败，请检查网络和保存位置后重试。";
const SPAWN_FAILED: &str = "下载进程未能启动，可重试";
const WORKER_ENDED: &str = "下载进程已结束，可重试";
const CANCELLED: &str = "已取消下载。重试时将复用已完成的文件。";
const COMPLETED: &str = "所选识别模型和分段模型已就绪";
const DOWNLOADING: &str = "downloading";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelSettings {
    pub selected_model: String,
    pub source: String,
    pub directory: Option<PathBuf>,
    pub model_file: Option<PathBuf>,
    pub device: String,
}

impl Default for ModelSettings {
    fn default() -> Self {
        Self {
            selected_model: "qwen-0.6b".into(),
            source: "huggingface".into(),
            directory: None,
            model_file: None,
            device: "vulkan".into(),
        }
    }
}

impl ModelSettings {
    pub fn load(path: &Path) -> Result<Self> {
        let Some(fields) = read_settings(path)? else {
            return Ok(Self::default());
        };
        let mut settings: Self = deserialize_settings(Value::Object(fields))?;
        settings.validate()?;
        if settings.source == "modelscope" {
            settings.source = SOURCE.into();
        }
        Ok(settings)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        write_settings(
            path,
            self,
            JsonOptions {
                ensure_ascii: false,
                indent: Some(2),
                ..JsonOptions::default()
            },
        )
    }

    pub fn validate(&self) -> Result<()> {
        let mut options = NativeQwenOptions::new(PathBuf::new(), PathBuf::new());
        options.device.clone_from(&self.device);
        if options.validate().is_err() {
            return Err(ServiceError::request_failed(
                "推理设备须为 cpu、vulkan 或 VulkanN",
            ));
        }
        if !NATIVE_CATALOG
            .iter()
            .any(|asset| asset.id == self.selected_model)
        {
            let known_endpoint = ENDPOINT_CATALOG
                .iter()
                .any(|asset| asset.id == self.selected_model);
            return Err(ServiceError::request_failed(if known_endpoint {
                "请选择识别模型"
            } else {
                "未知模型"
            }));
        }
        if !matches!(self.source.as_str(), "modelscope" | SOURCE) {
            return Err(ServiceError::request_failed("不支持的模型下载源"));
        }
        if self
            .directory
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(ServiceError::request_failed("模型存放目录须为绝对路径"));
        }
        if self
            .model_file
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(ServiceError::request_failed("模型文件须为绝对路径"));
        }
        Ok(())
    }

    pub fn from_request(request: ConfigureModels, current_device: &str) -> Self {
        Self {
            selected_model: request.selected_model,
            source: request.source,
            directory: request.directory,
            model_file: request.model_file,
            device: request.device.unwrap_or_else(|| current_device.into()),
        }
    }

    pub fn storage(&self, root: &Path) -> PathBuf {
        self.directory
            .clone()
            .unwrap_or_else(|| root.join("models"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelAssetDto {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub ready: bool,
    #[serde(serialize_with = "lc_meetings::path::serialize")]
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadProgress {
    Native { current: u64, total: u64 },
    Endpoint { current: u64, total: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDownload {
    pub target: String,
    pub generation: u64,
    pub state: String,
    pub message: String,
    pub progress: Option<DownloadProgress>,
}

impl Serialize for ModelDownload {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut output = serializer.serialize_struct(
            "ModelDownload",
            2 + 2 * usize::from(self.progress.is_some()) + 2 * usize::from(self.generation != 0),
        )?;
        output.serialize_field("state", &self.state)?;
        if self.generation != 0 {
            output.serialize_field("target", &self.target)?;
            output.serialize_field("generation", &self.generation)?;
        }
        match self.progress {
            Some(DownloadProgress::Native { current, total }) => {
                output.serialize_field("current", &current)?;
                output.serialize_field("total", &total)?;
                output.serialize_field("message", &self.message)?;
            }
            Some(DownloadProgress::Endpoint { current, total }) => {
                output.serialize_field("message", &self.message)?;
                output.serialize_field("current", &current)?;
                output.serialize_field("total", &total)?;
            }
            None => output.serialize_field("message", &self.message)?,
        }
        output.end()
    }
}

impl<'de> Deserialize<'de> for ModelDownload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default)]
            target: String,
            #[serde(default)]
            generation: u64,
            state: String,
            message: String,
            current: Option<u64>,
            total: Option<u64>,
        }

        let fields = Map::<String, Value>::deserialize(deserializer)?;
        let native_order = fields
            .keys()
            .take_while(|key| *key != "message")
            .any(|key| key == "current");
        let Fields {
            target,
            generation,
            state,
            message,
            current,
            total,
        } = serde_json::from_value(Value::Object(fields)).map_err(de::Error::custom)?;
        let progress = match (current, total) {
            (Some(current), Some(total)) if native_order => {
                Some(DownloadProgress::Native { current, total })
            }
            (Some(current), Some(total)) => Some(DownloadProgress::Endpoint { current, total }),
            (None, None) => None,
            _ => {
                return Err(de::Error::custom(
                    "both current and total are required for download progress",
                ));
            }
        };
        Ok(Self {
            target,
            generation,
            state,
            message,
            progress,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInventory {
    pub settings: ModelSettings,
    #[serde(serialize_with = "lc_meetings::path::serialize")]
    pub directory: PathBuf,
    pub assets: Vec<ModelAssetDto>,
    pub download: ModelDownload,
    pub sources: Vec<String>,
    pub runtime: String,
}

pub(crate) fn asset_file_size(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|metadata| metadata.len())
}

pub(crate) fn lock_destination(path: &Path) -> Result<fs::File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lc-download.lock");
    lc_meetings::ownership::try_acquire(Path::new(&name))
        .map_err(|error| ServiceError::request_failed(error.to_string()))?
        .ok_or_else(|| ServiceError::request_failed("其他实例正在下载该模型"))
}

pub(crate) fn require_empty(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(ServiceError::request_failed(CONFLICT)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(download_io(error)),
    }
}

pub(crate) fn download_io(error: io::Error) -> ServiceError {
    match error.kind() {
        io::ErrorKind::ConnectionAborted => cancellation_error(),
        io::ErrorKind::StorageFull => {
            ServiceError::new("download_disk", "保存位置的磁盘空间不足。")
        }
        io::ErrorKind::PermissionDenied => ServiceError::new(
            "download_access",
            "无法写入模型文件，请检查保存位置和权限。",
        ),
        io::ErrorKind::TimedOut => {
            ServiceError::new("download_timeout", "下载超时，请检查网络后重试。")
        }
        _ => ServiceError::request_failed(error.to_string()),
    }
}

fn cancellation_error() -> ServiceError {
    ServiceError::new("cancelled", CANCELLED)
}

/// Shared HTTP settings and cancellation for the assets of one download.
pub struct AssetDownload<'a> {
    http: &'a dyn HttpClient,
    cancellation: &'a dyn HttpCancellationScope,
    observer: &'a dyn Fn(ModelDownload),
}

impl<'a> AssetDownload<'a> {
    pub fn new(
        http: &'a dyn HttpClient,
        cancellation: &'a dyn HttpCancellationScope,
        observer: &'a dyn Fn(ModelDownload),
    ) -> Self {
        Self {
            http,
            cancellation,
            observer,
        }
    }

    pub(crate) fn check_cancelled(&self) -> Result<()> {
        if self.cancellation.is_cancelled() {
            return Err(cancellation_error());
        }
        Ok(())
    }

    pub(crate) fn send(
        &self,
        url: &str,
        mut headers: Headers,
    ) -> Result<(HttpResponse, Arc<dyn HttpCancellation>)> {
        self.check_cancelled()?;
        headers.push(("User-Agent".into(), USER_AGENT.into()));
        let timeout = Duration::from_secs(30);
        let exchange = self.http.prepare(HttpRequest {
            method: "GET".into(),
            url: url.into(),
            headers,
            body: vec![],
            connect_timeout: timeout,
            io_timeout: timeout,
            total_timeout: None,
            redirects: RedirectPolicy::NoHttpsDowngrade,
        })?;
        let handle = exchange.cancellation();
        self.cancellation.register_exchange(Arc::downgrade(&handle));
        let response = exchange.send()?;
        self.check_cancelled()?;
        if matches!(response.status, 401 | 403 | 404 | 429 | 500..=599) {
            let detail = match response.status {
                401 | 403 => "访问被拒绝，请检查下载权限。",
                404 => "未找到所选模型文件。",
                429 => "请求过于频繁，请稍后重试。",
                _ => "下载服务暂时不可用，请稍后重试。",
            };
            return Err(ServiceError::new(
                "download_http",
                format!("HTTP {} · {detail}", response.status),
            ));
        }
        Ok((response, handle))
    }

    pub(crate) fn read_chunks(
        &self,
        mut body: impl Read,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut chunk = vec![0; 256 * 1024];
        // Deliver short reads immediately, while retaining the 256 KiB
        // boundaries used by cancellation and resume. The UI observer throttles.
        let mut used = 0;
        loop {
            self.check_cancelled()?;
            match body.read(&mut chunk[used..]) {
                Ok(0) => return Ok(()),
                Ok(read) => {
                    self.check_cancelled()?;
                    consume(&chunk[used..used + read])?;
                    used = (used + read) % chunk.len();
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(download_io(error)),
            }
        }
    }

    pub(crate) fn progress(&self, message: &str, progress: Option<DownloadProgress>) -> Result<()> {
        self.check_cancelled()?;
        (self.observer)(ModelDownload {
            target: String::new(),
            generation: 0,
            state: DOWNLOADING.into(),
            message: message.into(),
            progress,
        });
        self.check_cancelled()
    }
}

/// Asset format checks after length checks. The application injects the absolute ORT DLL path.
pub trait AssetValidator: Send + Sync {
    fn native(&self, asset: &NativeAsset, path: &Path) -> bool;
    fn endpoint(&self, asset: &EndpointAsset, path: &Path) -> bool;
}

impl AssetValidator for EndpointValidator {
    fn native(&self, asset: &NativeAsset, path: &Path) -> bool {
        compatible_native(asset, path)
    }

    fn endpoint(&self, asset: &EndpointAsset, path: &Path) -> bool {
        self.validate_endpoint(asset, path).unwrap_or(false)
    }
}

type DownloadObserver = dyn Fn(ModelDownload) + Send + Sync;

struct State {
    settings: ModelSettings,
    download: ModelDownload,
    cancellation: Option<Arc<dyn HttpCancellationScope>>,
    generation: u64,
}

struct Shared {
    state: Mutex<State>,
    observer: Box<DownloadObserver>,
}

impl Shared {
    fn publish_locked(&self, state: &mut State, mut download: ModelDownload) {
        download.target.clone_from(&state.download.target);
        download.generation = state.generation;
        state.download = download.clone();
        if catch_unwind(AssertUnwindSafe(|| (self.observer)(download))).is_err() {
            crate::events::diagnostic(
                "ERROR",
                "models",
                format_args!("model download observer panicked"),
            );
        }
    }

    fn publish(&self, generation: u64, download: ModelDownload) {
        let mut state = self.state.lock();
        if generation != state.generation || state.download.state != DOWNLOADING {
            return;
        }
        if download.state != DOWNLOADING {
            state.cancellation = None;
        }
        self.publish_locked(&mut state, download);
    }
}

fn download_state(state: &str, message: &str) -> ModelDownload {
    ModelDownload {
        target: String::new(),
        generation: 0,
        state: state.into(),
        message: message.into(),
        progress: None,
    }
}

pub struct ModelManager {
    root: PathBuf,
    path: PathBuf,
    http: Arc<dyn HttpClient>,
    validator: Arc<dyn AssetValidator>,
    shared: Arc<Shared>,
    // Serialize settings changes, start, and cancellation through joining the old worker.
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl ModelManager {
    /// The observer may enqueue updates and must not re-enter the manager.
    pub fn new(
        root: impl Into<PathBuf>,
        ort_library: PathBuf,
        http: Arc<dyn HttpClient>,
        observer: impl Fn(ModelDownload) + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_validator(
            root,
            http,
            Arc::new(EndpointValidator::new(ort_library)),
            observer,
        )
    }

    pub fn with_validator(
        root: impl Into<PathBuf>,
        http: Arc<dyn HttpClient>,
        validator: Arc<dyn AssetValidator>,
        observer: impl Fn(ModelDownload) + Send + Sync + 'static,
    ) -> Result<Self> {
        let root = root.into();
        let path = root.join("data").join("model-settings.json");
        let settings = ModelSettings::load(&path)?;
        Ok(Self {
            root,
            path,
            http,
            validator,
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    settings,
                    download: download_state("idle", ""),
                    cancellation: None,
                    generation: (uuid::Uuid::new_v4().as_u128() >> 80) as u64,
                }),
                observer: Box::new(observer),
            }),
            worker: Mutex::new(None),
        })
    }

    pub(crate) fn override_device(&self, device: String) {
        self.shared.state.lock().settings.device = device;
    }

    pub fn settings(&self) -> ModelSettings {
        self.shared.state.lock().settings.clone()
    }

    pub fn download_state(&self) -> ModelDownload {
        self.shared.state.lock().download.clone()
    }

    pub fn busy(&self) -> bool {
        self.shared.state.lock().download.state == DOWNLOADING
    }

    pub fn inventory(&self, actual_device: Option<&str>) -> ModelInventory {
        let (mut settings, download) = {
            let state = self.shared.state.lock();
            (state.settings.clone(), state.download.clone())
        };
        if let Some(device) = actual_device {
            settings.device = device.into();
        }
        let directory = settings.storage(&self.root);
        let mut assets = Vec::with_capacity(NATIVE_CATALOG.len() + ENDPOINT_CATALOG.len());
        for asset in NATIVE_CATALOG {
            let storage = model_location(&settings, asset.id, &directory);
            let path =
                locate_native_with(asset, storage, &|path| self.validator.native(asset, path));
            assets.push(asset_dto(asset.id, asset.name, "asr", path));
        }
        for asset in ENDPOINT_CATALOG {
            let path = local_endpoint_asset(asset, &directory, &|path| {
                self.validator.endpoint(asset, path)
            });
            assets.push(asset_dto(asset.id, asset.name, "segmentation", path));
        }
        ModelInventory {
            settings,
            directory,
            assets,
            download,
            sources: vec![SOURCE.into()],
            runtime: RUNTIME.into(),
        }
    }

    pub fn configure(&self, settings: ModelSettings) -> Result<()> {
        self.configure_checked(settings, false)
    }

    pub(crate) fn configure_checked(
        &self,
        settings: ModelSettings,
        require_ready: bool,
    ) -> Result<()> {
        let _commands = self.worker.lock();
        self.validate_selection(&settings)?;
        if require_ready {
            let directory = settings.storage(&self.root);
            let selected = selected_native(&settings);
            let path = model_location(&settings, selected.id, &directory);
            if locate_native_with(selected, path, &|file| {
                self.validator.native(selected, file)
            })
            .is_none()
            {
                return Err(ServiceError::request_failed(
                    "所选识别模型尚未就绪。请下载模型或选择可用的本地文件。",
                ));
            }
            for asset in ENDPOINT_CATALOG {
                if local_endpoint_asset(asset, &directory, &|file| {
                    self.validator.endpoint(asset, file)
                })
                .is_none()
                {
                    return Err(ServiceError::request_failed(
                        "分段模型尚未就绪。请先下载所需模型。",
                    ));
                }
            }
        }
        settings.save(&self.path)?;
        let mut state = self.shared.state.lock();
        if state.download.target != "speakers"
            && (settings.directory != state.settings.directory
                || settings.model_file != state.settings.model_file
                || settings.selected_model != state.settings.selected_model)
        {
            state.download = download_state("idle", "");
        }
        state.settings = settings;
        Ok(())
    }

    fn validate_selection(&self, settings: &ModelSettings) -> Result<()> {
        settings.validate()?;
        if self.busy() {
            return Err(ServiceError::request_failed("请先完成或取消当前模型下载"));
        }
        if let Some(path) = &settings.model_file {
            let asset = selected_native(settings);
            if locate_native_with(asset, path, &|file| self.validator.native(asset, file)).is_none()
            {
                return Err(ServiceError::request_failed(
                    "所选模型文件与当前运行时、型号或精度不兼容",
                ));
            }
        }
        if settings.source != SOURCE {
            return Err(ServiceError::request_failed("请选择可用的模型下载源"));
        }
        Ok(())
    }

    /// Download a draft without switching the active model or persisting the draft.
    pub fn start_selection(&self, settings: ModelSettings) -> Result<ModelDownload> {
        self.validate_selection(&settings)?;
        self.start_target(None, Some(settings), |task| {
            thread::Builder::new()
                .name("model-download".into())
                .spawn(task)
        })
    }

    pub fn start(&self) -> Result<ModelDownload> {
        self.start_with(|task| {
            thread::Builder::new()
                .name("model-download".into())
                .spawn(task)
        })
    }

    fn start_with(
        &self,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>,
    ) -> Result<ModelDownload> {
        self.start_target(None, None, spawn)
    }

    pub(crate) fn download_voices(&self, dir: PathBuf) -> Result<ModelDownload> {
        self.start_target(Some(dir), None, |task| {
            thread::Builder::new()
                .name("speaker-download".into())
                .spawn(task)
        })
    }

    fn start_target(
        &self,
        voice_dir: Option<PathBuf>,
        selection: Option<ModelSettings>,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>,
    ) -> Result<ModelDownload> {
        let mut worker = self.worker.lock();
        if self.busy() {
            return Err(ServiceError::request_failed("模型正在下载"));
        }
        join_download(worker.take());
        let cancellation = self.http.cancellation_scope();
        let speakers = voice_dir.is_some();
        let mut initial = download_state(DOWNLOADING, PREPARING);
        initial.target = if speakers { "speakers" } else { "recognition" }.into();
        let (settings, generation) = {
            let mut state = self.shared.state.lock();
            state.generation += 1;
            initial.generation = state.generation;
            state.download = initial.clone();
            state.cancellation = Some(Arc::clone(&cancellation));
            (
                selection.unwrap_or_else(|| state.settings.clone()),
                state.generation,
            )
        };
        let storage = settings.storage(&self.root);
        let shared = Arc::clone(&self.shared);
        let http = Arc::clone(&self.http);
        let validator = Arc::clone(&self.validator);
        let task = Box::new(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                if let Some(folder) = voice_dir {
                    let notify = |state| shared.publish(generation, state);
                    let download =
                        AssetDownload::new(http.as_ref(), cancellation.as_ref(), &notify);
                    return download_speakers(&folder, &download);
                }
                download_selected(
                    &settings,
                    &storage,
                    http.as_ref(),
                    validator.as_ref(),
                    cancellation.as_ref(),
                    &|state| shared.publish(generation, state),
                )
            }));
            let terminal = match result {
                Ok(Ok(())) if speakers => download_state("completed", "声纹识别模型已就绪"),
                Ok(Ok(())) => download_state("completed", COMPLETED),
                Ok(Err(error)) if error.message == CONFLICT => download_state("failed", CONFLICT),
                Ok(Err(error))
                    if matches!(
                        &*error.code,
                        "download_disk" | "download_access" | "download_http" | "download_timeout"
                    ) =>
                {
                    download_state("failed", &error.message)
                }
                Ok(Err(_)) => download_state("failed", FAILED),
                Err(_) => download_state("failed", WORKER_ENDED),
            };
            shared.publish(generation, terminal);
        });
        match spawn(task) {
            Ok(handle) => {
                *worker = Some(handle);
                Ok(initial)
            }
            Err(_) => {
                self.shared
                    .publish(generation, download_state("failed", SPAWN_FAILED));
                Err(ServiceError::request_failed(SPAWN_FAILED))
            }
        }
    }

    pub fn cancel(&self) {
        let _ = self.cancel_matching(None);
    }

    pub(crate) fn cancel_matching(&self, expected: Option<(&str, u64)>) -> Result<()> {
        let mut worker = self.worker.lock();
        let cancellation = {
            let mut state = self.shared.state.lock();
            if let Some((target, generation)) = expected
                && (state.download.target != target
                    || state.generation != generation
                    || state.cancellation.is_none())
            {
                return Err(ServiceError::request_failed(
                    "下载任务已变化，请刷新后重试。",
                ));
            }
            let cancellation = state.cancellation.take();
            if cancellation.is_some() {
                self.shared
                    .publish_locked(&mut state, download_state("cancelled", CANCELLED));
            }
            cancellation
        };
        if let Some(cancellation) = cancellation {
            cancellation.cancel();
        }
        join_download(worker.take());
        Ok(())
    }

    pub fn close(&self) {
        self.cancel();
    }
}

impl Drop for ModelManager {
    fn drop(&mut self) {
        self.close();
    }
}

fn join_download(worker: Option<JoinHandle<()>>) {
    if let Some(worker) = worker {
        let _ = worker.join();
    }
}

fn asset_dto(id: &str, name: &str, kind: &str, path: Option<PathBuf>) -> ModelAssetDto {
    ModelAssetDto {
        id: id.into(),
        name: name.into(),
        kind: kind.into(),
        ready: path.is_some(),
        path: path.unwrap_or_default(),
    }
}

fn model_location<'a>(settings: &'a ModelSettings, asset_id: &str, storage: &'a Path) -> &'a Path {
    if asset_id == settings.selected_model
        && let Some(file) = &settings.model_file
    {
        return file;
    }
    storage
}

fn selected_native(settings: &ModelSettings) -> &NativeAsset {
    NATIVE_CATALOG
        .iter()
        .find(|asset| asset.id == settings.selected_model)
        .expect("model settings contain a valid ASR selection")
}

fn download_speakers(folder: &Path, download: &AssetDownload<'_>) -> Result<()> {
    use std::io::Write;
    let assets = [
        (
            "campplus.onnx",
            28281139u64,
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx",
        ),
        (
            "segmentation.onnx",
            5992913,
            "https://huggingface.co/csukuangfj/sherpa-onnx-pyannote-segmentation-3-0/resolve/main/model.onnx",
        ),
        (
            "eres2net.onnx",
            39593762,
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx",
        ),
    ];
    fs::create_dir_all(folder).map_err(download_io)?;
    let missing: Vec<_> = assets
        .into_iter()
        .filter(|(name, size, _)| asset_file_size(&folder.join(name)) != Some(*size))
        .collect();
    let bytes = missing.iter().map(|(_, size, _)| size).sum::<u64>();
    let mut finished = 0;
    for (name, total, url) in missing {
        download.check_cancelled()?;
        let path = folder.join(name);
        if asset_file_size(&path) == Some(total) {
            finished += total;
            continue;
        }
        if path.exists() {
            return Err(ServiceError::request_failed(CONFLICT));
        }
        let tmp = folder.join(format!("{}.download", uuid::Uuid::new_v4()));
        let mut output = fs::File::create_new(&tmp).map_err(download_io)?;
        let result = (|| {
            let report = |current| {
                download.progress(
                    name,
                    Some(DownloadProgress::Endpoint {
                        current: finished + current,
                        total: bytes,
                    }),
                )
            };
            report(0)?;
            let (mut response, _cancel) = download.send(url, Vec::new())?;
            if response.status != 200 {
                return Err(ServiceError::request_failed(FAILED));
            }
            let mut current = 0;
            let mut last = None;
            download.read_chunks(&mut response.body, |chunk| {
                current += chunk.len() as u64;
                if current > total {
                    return Err(ServiceError::request_failed(FAILED));
                }
                output.write_all(chunk).map_err(download_io)?;
                let now = Instant::now();
                if current == total || last.is_none_or(|t| now.duration_since(t).as_millis() >= 200)
                {
                    last = Some(now);
                    report(current)?;
                }
                Ok(())
            })?;
            if current != total {
                return Err(ServiceError::request_failed(FAILED));
            }
            output.sync_all().map_err(download_io)?;
            download.check_cancelled()?;
            fs::hard_link(&tmp, &path).map_err(download_io)
        })();
        drop(output);
        let _ = fs::remove_file(&tmp);
        result?;
        finished += total;
    }
    Ok(())
}

fn download_selected(
    settings: &ModelSettings,
    storage: &Path,
    http: &dyn HttpClient,
    validator: &dyn AssetValidator,
    cancellation: &dyn HttpCancellationScope,
    publish: &dyn Fn(ModelDownload),
) -> Result<()> {
    let last = std::cell::Cell::new(None::<Instant>);
    let throttled = |state: ModelDownload| {
        let now = Instant::now();
        let finished = matches!(state.progress, Some(DownloadProgress::Native { current, total } | DownloadProgress::Endpoint { current, total }) if current == total);
        if finished
            || last
                .get()
                .is_none_or(|previous| now.duration_since(previous) >= Duration::from_millis(200))
        {
            last.set(Some(now));
            publish(state);
        }
    };
    let download = AssetDownload::new(http, cancellation, &throttled);
    let native = selected_native(settings);
    download.check_cancelled()?;
    publish(download_state(
        DOWNLOADING,
        &format!("准备 {}", native.name),
    ));
    download_native_asset(
        native,
        model_location(settings, native.id, storage),
        &settings.source,
        &download,
        &|path| validator.native(native, path),
    )?;
    for asset in ENDPOINT_CATALOG {
        last.set(None);
        download.check_cancelled()?;
        publish(download_state(DOWNLOADING, &format!("准备 {}", asset.name)));
        download_endpoint_asset(asset, storage, &download, &|path| {
            validator.endpoint(asset, path)
        })?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/http.rs"]
mod test_http;

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
pub(crate) mod test_support;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_models_clears_stale_completion_and_preserves_device_override() {
        let root = test_support::Scratch::new();
        let manager = ModelManager::new(
            root.path(),
            root.path().join("unused"),
            Arc::new(test_http::FakeHttp::new(|_, _| panic!())),
            |_| {},
        )
        .unwrap();
        manager.override_device("cpu".into());
        assert_eq!(manager.inventory(None).settings.device, "cpu");
        for settings in [
            ModelSettings {
                directory: Some(root.path().join("elsewhere")),
                ..manager.settings()
            },
            ModelSettings {
                selected_model: "qwen-1.7b".into(),
                ..manager.settings()
            },
        ] {
            manager.shared.state.lock().download = download_state("completed", COMPLETED);
            let original = manager.settings();
            assert!(manager.configure_checked(settings.clone(), true).is_err());
            assert_eq!(manager.settings(), original);
            manager.configure(settings.clone()).unwrap();
            let result = manager.inventory(None);
            assert_eq!(result.settings, settings);
            assert_eq!(result.download.state, "idle");
            assert!(result.download.message.is_empty());
        }
    }

    #[test]
    fn short_reads_report_bytes_before_eof_and_voice_download_skips_ready_files() {
        let scratch = test_support::Scratch::new();
        let folder = scratch.path();
        fs::File::create(folder.join("campplus.onnx"))
            .unwrap()
            .set_len(28_281_139)
            .unwrap();
        let http = test_http::FakeHttp::new(|request, _| {
            let size = if request.url.contains("segmentation") {
                5_992_913
            } else {
                39_593_762
            };
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(io::repeat(0).take(size)),
            })
        });
        let cancel = http.cancellation_scope();
        let updates = Mutex::new(Vec::new());
        let notify = |value: ModelDownload| {
            if let Some(DownloadProgress::Endpoint { current, total }) = value.progress {
                updates.lock().push((value.message, current, total));
            }
        };
        let download = AssetDownload::new(&http, cancel.as_ref(), &notify);
        let mut reads = Vec::new();
        download
            .read_chunks(
                io::Cursor::new([1; 128]).chain(io::Cursor::new([2; 32])),
                |data| {
                    reads.push(data.len());
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(reads, [128, 32]);
        download_speakers(folder, &download).unwrap();
        let updates = updates.lock();
        let total = 5_992_913 + 39_593_762;
        assert!(updates.iter().all(|(_, _, n)| *n == total));
        assert!(updates.windows(2).all(|w| w[0].1 <= w[1].1));
        assert!(
            updates
                .iter()
                .any(|(name, n, _)| name == "eres2net.onnx" && *n == 5_992_913)
        );
        assert_eq!(updates.last().unwrap().1, total);
    }

    #[test]
    fn scoped_cancellation_and_conflict_are_target_specific() {
        let scratch = test_support::Scratch::new();
        let manager = ModelManager::new(
            scratch.path(),
            scratch.path().join("onnxruntime.dll"),
            Arc::new(test_http::FakeHttp::new(|_, _| {
                panic!("unexpected network")
            })),
            |_| {},
        )
        .unwrap();
        let first = manager.start_with(|_| Ok(thread::spawn(|| {}))).unwrap();
        assert!(
            manager
                .cancel_matching(Some(("speakers", first.generation)))
                .is_err()
        );
        assert!(manager.busy());
        manager
            .cancel_matching(Some(("recognition", first.generation)))
            .unwrap();
        let folder = scratch.path().join("speakers");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("campplus.onnx"), b"conflict").unwrap();
        let second = manager
            .start_target(Some(folder.clone()), None, |_| Ok(thread::spawn(|| {})))
            .unwrap();
        assert!(
            manager
                .cancel_matching(Some(("speakers", first.generation)))
                .is_err()
        );
        assert!(
            manager
                .cancel_matching(Some(("recognition", second.generation)))
                .is_err()
        );
        manager
            .cancel_matching(Some(("speakers", second.generation)))
            .unwrap();
        manager.download_voices(folder).unwrap();
        join_download(manager.worker.lock().take());
        let value = manager.download_state();
        assert_eq!(value.target, "speakers");
        assert_eq!(value.message, CONFLICT);
        assert_eq!(
            serde_json::to_value(&value).unwrap()["generation"],
            value.generation
        );
    }

    #[test]
    fn test_download_process_start_failure_does_not_stay_busy() {
        let scratch = test_support::Scratch::new();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&updates);
        let manager = ModelManager::new(
            scratch.path(),
            scratch.path().join("onnxruntime.dll"),
            Arc::new(test_http::FakeHttp::new(|_, _| {
                panic!("spawn failure cannot send HTTP")
            })),
            move |state| observed.lock().push(state),
        )
        .unwrap();

        let error = manager
            .start_with(|_| Err(io::Error::other("fixture spawn failure")))
            .unwrap_err();
        assert_eq!(error.message, SPAWN_FAILED);
        assert!(!manager.busy());
        assert_eq!(manager.download_state().state, "failed");
        assert_eq!(updates.lock().last().unwrap().state, "failed");
        manager
            .configure(ModelSettings {
                selected_model: "qwen-1.7b".into(),
                ..ModelSettings::default()
            })
            .unwrap();
        assert_eq!(manager.settings().selected_model, "qwen-1.7b");
    }
}
