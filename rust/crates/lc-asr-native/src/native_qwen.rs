use std::cell::RefCell;
use std::sync::Arc;
use std::time::Instant;

use lc_asr_core::{
    AsrError, AudioData, EngineState, EngineStatus, LANGUAGES, Recognition, RecognitionEngine,
    Result, StartupObserver, StartupState, StartupTimer,
};
use lc_pycompat::round_ndigits;
use parking_lot::{Mutex, ReentrantMutex};

use crate::native_binding::NativeSession;
use crate::{NativeBinding, NativeQwenOptions, RUNTIME_VERSION, inspect_qwen_gguf};

struct Runtime {
    binding: Option<NativeBinding>,
    session: Option<NativeSession>,
}

pub struct NativeQwenEngine {
    settings: NativeQwenOptions,
    runtime: ReentrantMutex<RefCell<Runtime>>,
    status: Mutex<EngineStatus>,
    observer: Option<Arc<StartupObserver<'static>>>,
}

impl NativeQwenEngine {
    pub fn new(settings: NativeQwenOptions) -> Result<Self> {
        Self::build(settings, None, None)
    }

    pub fn with_progress(
        settings: NativeQwenOptions,
        observer: Arc<StartupObserver<'static>>,
    ) -> Result<Self> {
        Self::build(settings, None, Some(observer))
    }

    pub fn with_binding(settings: NativeQwenOptions, binding: NativeBinding) -> Result<Self> {
        Self::build(settings, Some(binding), None)
    }

    fn build(
        settings: NativeQwenOptions,
        binding: Option<NativeBinding>,
        observer: Option<Arc<StartupObserver<'static>>>,
    ) -> Result<Self> {
        settings.validate()?;
        Ok(Self {
            status: Mutex::new(EngineStatus::new(&settings.model_id)),
            settings,
            runtime: ReentrantMutex::new(RefCell::new(Runtime {
                binding,
                session: None,
            })),
            observer,
        })
    }

    pub fn settings(&self) -> &NativeQwenOptions {
        &self.settings
    }

    fn load_runtime(&self, runtime: &RefCell<Runtime>, startup: &StartupTimer<'_>) -> Result<()> {
        let started = Instant::now();
        if !self.settings.model_path.is_file() {
            return Err(AsrError::new("model_missing", "找不到 GGUF 模型。"));
        }
        startup.phase("native_model_validate", || {
            let metadata = inspect_qwen_gguf(&self.settings.model_path)?;
            if metadata.precision != self.settings.precision {
                return Err(AsrError::new("invalid_model", "模型精度与配置不匹配。"));
            }
            if !self.settings.model_id.ends_with(metadata.model_size) {
                return Err(AsrError::new(
                    "invalid_model",
                    "模型参数规模与选择的型号不匹配。",
                ));
            }
            Ok(())
        })?;
        startup.phase("native_library", || {
            let mut runtime = runtime.borrow_mut();
            if runtime.binding.is_none() {
                runtime.binding = Some(NativeBinding::load(&self.settings.library_path)?);
            }
            Ok::<_, AsrError>(())
        })?;
        let session = startup.phase("native_weights", || {
            runtime
                .borrow()
                .binding
                .as_ref()
                .expect("binding loaded")
                .open(&self.settings)
        })?;
        let device = session.device().into();
        let description = session.device_name().into();
        runtime.borrow_mut().session = Some(session);
        let mut status = self.status.lock();
        status.state = EngineState::Ready;
        status.device = Some(device);
        status.device_name = Some(description);
        status.runtime_version = Some(RUNTIME_VERSION.into());
        status.dtype = Some(self.settings.precision.clone());
        status.load_count += 1;
        status.load_seconds = round_ndigits(started.elapsed().as_secs_f64(), 4);
        Ok(())
    }
}

impl RecognitionEngine for NativeQwenEngine {
    fn status(&self) -> EngineStatus {
        self.status.lock().clone()
    }

    fn load(&self) -> Result<()> {
        let runtime = self.runtime.lock();
        let startup = StartupTimer::new(self.observer.as_deref());
        if runtime.borrow().session.is_some() {
            startup.emit("native_model", StartupState::Reused, 0.0);
            return Ok(());
        }
        {
            let mut status = self.status.lock();
            status.state = EngineState::Loading;
            status.last_error = None;
        }
        let result = self.load_runtime(&runtime, &startup);
        if let Err(error) = &result {
            let mut status = self.status.lock();
            status.state = EngineState::Error;
            status.last_error = Some(error.message.clone());
        }
        result
    }

    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<Recognition> {
        let runtime = self.runtime.lock();
        let mut runtime = runtime.borrow_mut();
        let session = runtime.session.as_mut().ok_or_else(model_not_ready)?;
        if audio.is_silent() {
            return Ok(Recognition {
                text: String::new(),
                language: "unknown".into(),
            });
        }
        let hint = LANGUAGES
            .iter()
            .find(|(_, name)| Some(*name) == language)
            .map(|(code, _)| *code)
            .or(language);
        let mut result = session.recognize(audio.samples(), hint, context)?;
        if result.language.is_empty() {
            result.language = language
                .filter(|value| !value.is_empty())
                .unwrap_or("unknown")
                .into();
        } else if let Some((_, name)) = LANGUAGES.iter().find(|(code, _)| *code == result.language)
        {
            result.language = (*name).into();
        }
        Ok(result)
    }

    fn close(&self) -> Result<()> {
        let runtime = self.runtime.lock();
        let session = runtime.borrow_mut().session.take();
        drop(session);
        self.status.lock().state = EngineState::Unloaded;
        Ok(())
    }

    fn warmup(&self) -> Result<()> {
        let runtime = self.runtime.lock();
        let mut inner = runtime.borrow_mut();
        let result = inner
            .session
            .as_mut()
            .ok_or_else(model_not_ready)?
            .warmup(self.settings.max_new_tokens);
        if let Err(error) = &result
            && error.code == "native_parameter_failed"
        {
            drop(inner.session.take());
            let mut status = self.status.lock();
            status.state = EngineState::Error;
            status.last_error = Some(error.message.clone());
        }
        result
    }
}

fn model_not_ready() -> AsrError {
    AsrError::new("model_not_ready", "模型尚未加载。")
}
