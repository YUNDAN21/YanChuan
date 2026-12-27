//! Smart Turn CPU endpoint detection with Whisper-compatible input features.

use std::path::Path;
use std::sync::Arc;

use lc_asr_core::{AsrError, EndpointDetector, Result};
use lc_ort::{DEFAULT_CPU_THREADS, InferenceSession, Tensor, cpu_session};
use lc_whisper_features::WhisperEndpointFeatures;
use parking_lot::Mutex;

pub const CONTEXT_SAMPLES: usize = 128_000;
pub const INPUT_NAMES: &[&str] = &["input_features"];

pub struct SmartTurnEndpoint {
    session: Arc<dyn InferenceSession>,
    features: Mutex<WhisperEndpointFeatures>,
}

impl SmartTurnEndpoint {
    pub fn new(session: Arc<dyn InferenceSession>) -> Self {
        Self {
            session,
            features: Mutex::new(WhisperEndpointFeatures::new(CONTEXT_SAMPLES)),
        }
    }

    pub fn from_path(model_path: impl AsRef<Path>, dll_path: impl AsRef<Path>) -> Result<Self> {
        Self::from_path_with_threads(model_path, dll_path, DEFAULT_CPU_THREADS)
    }

    pub fn from_path_with_threads(
        model_path: impl AsRef<Path>,
        dll_path: impl AsRef<Path>,
        threads: usize,
    ) -> Result<Self> {
        Ok(Self::new(Arc::new(cpu_session(
            model_path, dll_path, threads,
        )?)))
    }

    pub fn providers(&self) -> &[&str] {
        self.session.providers()
    }

    pub fn prepare(&self) -> Result<()> {
        self.probability(&vec![0.0; self.context_samples()])?;
        Ok(())
    }
}

impl EndpointDetector for SmartTurnEndpoint {
    fn context_samples(&self) -> usize {
        CONTEXT_SAMPLES
    }

    fn probability(&self, pcm: &[f32]) -> Result<f64> {
        // Keep feature extraction and inference in the same critical section.
        let features = self.features.lock();
        let data = features.extract(pcm)?;
        let outputs = self.session.run(&[(
            "input_features",
            Tensor::F32 {
                shape: &features.shape(),
                data: &data,
            },
        )])?;
        outputs
            .first()
            .and_then(|output| output.first())
            .copied()
            .filter(|value| (0.0..=1.0).contains(value))
            .map(f64::from)
            .ok_or_else(|| AsrError::new("inference_failed", "Smart Turn 推理输出格式无效。"))
    }
}
