use lc_pycompat::strip;
use serde::{Deserialize, Serialize};

pub const SAMPLE_RATE: u32 = 16_000;
pub const LANGUAGES: [(&str, &str); 3] = [("zh", "Chinese"), ("ja", "Japanese"), ("en", "English")];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AsrError {
    pub code: String,
    pub message: String,
}

impl AsrError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, AsrError>;

/// Validate a contiguous mono f32 slice. Rust's input type fixes rank and dtype.
pub fn validated_pcm(samples: &[f32], allow_empty: bool) -> Result<&[f32]> {
    if (!allow_empty && samples.is_empty()) || samples.iter().any(|sample| !sample.is_finite()) {
        return Err(AsrError::new(
            "invalid_audio",
            "输入必须是有效的 16 kHz 单声道浮点 PCM。",
        ));
    }
    Ok(samples)
}

pub fn normalize_language(value: Option<&str>) -> Result<Option<&'static str>> {
    let language = value.map_or("", strip);
    if language.is_empty() || language.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    LANGUAGES
        .iter()
        .find(|(code, _)| language.eq_ignore_ascii_case(code))
        .map(|(_, name)| Some(*name))
        .ok_or_else(|| {
            AsrError::new(
                "unsupported_language",
                "language 必须是 auto、zh、ja 或 en。",
            )
        })
}

/// Validated PCM and its original duration, which may differ by one sample
/// after resampling. Accessors preserve the invariant after construction.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioData {
    samples: Vec<f32>,
    sample_rate: u32,
    duration_seconds: f64,
    is_silent: bool,
}

impl AudioData {
    pub fn new(
        samples: impl Into<Vec<f32>>,
        sample_rate: u32,
        duration_seconds: f64,
        is_silent: bool,
    ) -> Result<Self> {
        let samples = samples.into();
        validated_pcm(&samples, false)?;
        Self::with_valid_pcm(samples, sample_rate, duration_seconds, Some(is_silent))
    }

    pub fn from_pcm16k(samples: impl Into<Vec<f32>>, duration: Option<f64>) -> Result<Self> {
        let samples = samples.into();
        validated_pcm(&samples, false)?;
        let duration = duration.unwrap_or(samples.len() as f64 / f64::from(SAMPLE_RATE));
        Self::with_valid_pcm(samples, SAMPLE_RATE, duration, None)
    }

    fn with_valid_pcm(
        samples: Vec<f32>,
        sample_rate: u32,
        duration_seconds: f64,
        declared_silent: Option<bool>,
    ) -> Result<Self> {
        let expected_duration = samples.len() as f64 / f64::from(SAMPLE_RATE);
        if sample_rate != SAMPLE_RATE
            || !duration_seconds.is_finite()
            || duration_seconds <= 0.0
            || (duration_seconds - expected_duration).abs() > 1.0 / f64::from(SAMPLE_RATE) + 1e-9
        {
            return Err(AsrError::new(
                "invalid_audio",
                "音频必须为 16 kHz，时长须与采样帧数一致。",
            ));
        }
        let is_silent = pcm_is_silent(&samples);
        if declared_silent.is_some_and(|declared| declared != is_silent) {
            return Err(AsrError::new("invalid_audio", "静音标记与音频内容不一致。"));
        }
        Ok(Self {
            samples,
            sample_rate,
            duration_seconds,
            is_silent,
        })
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    pub fn into_samples(self) -> Vec<f32> {
        self.samples
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn duration_seconds(&self) -> f64 {
        self.duration_seconds
    }

    pub fn is_silent(&self) -> bool {
        self.is_silent
    }
}

fn pcm_is_silent(samples: &[f32]) -> bool {
    // NumPy compares the float32 maximum against a float32 scalar threshold.
    samples.iter().all(|sample| sample.abs() <= 1e-7_f32)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recognition {
    pub text: String,
    pub language: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    #[default]
    Unloaded,
    Loading,
    Ready,
    Error,
}

// Shared by the text crate's wire types without adding a direct dependency there.
#[doc(hidden)]
pub use serde as asr_serde;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineStatus {
    pub model_id: String,
    pub backend: String,
    pub state: EngineState,
    pub device: Option<String>,
    pub dtype: Option<String>,
    pub load_count: u64,
    pub load_seconds: f64,
    pub last_error: Option<String>,
    pub supports_streaming: bool,
    pub runtime_version: Option<String>,
    pub device_name: Option<String>,
}

impl crate::Serializable for EngineStatus {}

impl EngineStatus {
    pub fn new(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            backend: "qwen3-ggml-vulkan".into(),
            state: EngineState::Unloaded,
            device: None,
            dtype: None,
            load_count: 0,
            load_seconds: 0.0,
            last_error: None,
            supports_streaming: false,
            runtime_version: None,
            device_name: None,
        }
    }
}
