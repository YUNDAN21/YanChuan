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
const PREPARING: &str = "正在准备下载";
const FAILED: &str = "模型下载失败，请检查网络或切换下载源后重试";
const SPAWN_FAILED: &str = "下载进程未能启动，可重试";
const WORKER_ENDED: &str = "下载进程已结束，可重试";
const CANCELLED: &str = "下载已取消；重试会复用已下载的缓存";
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
    pub state: String,
    pub message: String,
    pub progress: Option<DownloadProgress>,
}

impl Serialize for ModelDownload {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut output = serializer
            .serialize_struct("ModelDownload", if self.progress.is_some() { 4 } else { 2 })?;
        output.serialize_field("state", &self.state)?;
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

pub(crate) fn download_io(error: io::Error) -> ServiceError {
    match error.kind() {
        io::ErrorKind::ConnectionAborted => cancellation_error(),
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
        Ok((response, handle))
    }

    pub(crate) fn read_chunks(
        &self,
        mut body: impl Read,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut chunk = vec![0; 256 * 1024];
        loop {
            let mut used = 0;
            while used < chunk.len() {
                self.check_cancelled()?;
                match body.read(&mut chunk[used..]) {
                    Ok(0) => break,
                    Ok(read) => used += read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(download_io(error)),
                }
            }
            if used > 0 {
                self.check_cancelled()?;
                consume(&chunk[..used])?;
            }
            if used < chunk.len() {
                return Ok(());
            }
        }
    }

    pub(crate) fn progress(&self, message: &str, progress: Option<DownloadProgress>) -> Result<()> {
        self.check_cancelled()?;
        (self.observer)(ModelDownload {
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
    fn publish_locked(&self, state: &mut State, download: ModelDownload) {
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
                    generation: 0,
                }),
                observer: Box::new(observer),
            }),
            worker: Mutex::new(None),
        })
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
        let _commands = self.worker.lock();
        settings.validate()?;
        if self.busy() {
            return Err(ServiceError::request_failed("请先完成或取消当前模型下载"));
        }
        if let Some(path) = &settings.model_file {
            let asset = selected_native(&settings);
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
        settings.save(&self.path)?;
        self.shared.state.lock().settings = settings;
        Ok(())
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
        let mut worker = self.worker.lock();
        if self.busy() {
            return Err(ServiceError::request_failed("模型正在下载"));
        }
        join_download(worker.take());
        let cancellation = self.http.cancellation_scope();
        let initial = download_state(DOWNLOADING, PREPARING);
        let (settings, generation) = {
            let mut state = self.shared.state.lock();
            state.generation += 1;
            state.download = initial.clone();
            state.cancellation = Some(Arc::clone(&cancellation));
            (state.settings.clone(), state.generation)
        };
        let storage = settings.storage(&self.root);
        let shared = Arc::clone(&self.shared);
        let http = Arc::clone(&self.http);
        let validator = Arc::clone(&self.validator);
        let task = Box::new(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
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
                Ok(Ok(())) => download_state("completed", COMPLETED),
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
        let mut worker = self.worker.lock();
        let cancellation = {
            let mut state = self.shared.state.lock();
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

fn download_selected(
    settings: &ModelSettings,
    storage: &Path,
    http: &dyn HttpClient,
    validator: &dyn AssetValidator,
    cancellation: &dyn HttpCancellationScope,
    publish: &dyn Fn(ModelDownload),
) -> Result<()> {
    let last = std::cell::Cell::new(None::<Instant>);
    let throttled = |state| {
        let now = Instant::now();
        if last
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
