//! Silero CPU voice activity detection with per-stream recurrent state.

use std::path::Path;
use std::sync::Arc;

use lc_asr_core::{AsrError, Result, SAMPLE_RATE, SpeechDetector, validated_pcm};
use lc_ort::{DEFAULT_CPU_THREADS, InferenceSession, Tensor, cpu_session};

pub const FRAME_SAMPLES: usize = 512;
pub const INPUT_NAMES: &[&str] = &["input", "state", "sr"];
const CONTEXT_SAMPLES: usize = 64;
const STATE_SHAPE: [usize; 3] = [2, 1, 128];
const STATE_VALUES: usize = STATE_SHAPE[0] * STATE_SHAPE[1] * STATE_SHAPE[2];

pub struct SileroVADModel {
    session: Arc<dyn InferenceSession>,
}

impl SileroVADModel {
    pub fn new(session: Arc<dyn InferenceSession>) -> Self {
        Self { session }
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
        self.create_detector().probability(&[0.0; FRAME_SAMPLES])?;
        Ok(())
    }

    pub fn create_detector(&self) -> SileroSpeechDetector {
        SileroSpeechDetector::new(Arc::clone(&self.session))
    }
}

pub struct SileroSpeechDetector {
    session: Arc<dyn InferenceSession>,
    state: [f32; STATE_VALUES],
    context: [f32; CONTEXT_SAMPLES],
}

impl SileroSpeechDetector {
    pub fn new(session: Arc<dyn InferenceSession>) -> Self {
        Self {
            session,
            state: [0.0; STATE_VALUES],
            context: [0.0; CONTEXT_SAMPLES],
        }
    }
}

impl SpeechDetector for SileroSpeechDetector {
    fn frame_samples(&self) -> usize {
        FRAME_SAMPLES
    }

    fn probability(&mut self, pcm: &[f32]) -> Result<f64> {
        let pcm = validated_pcm(pcm, false)?;
        if pcm.len() != FRAME_SAMPLES {
            return Err(AsrError::new(
                "invalid_audio",
                "Silero 接收每帧 512 个 16 kHz 样本。",
            ));
        }

        let mut audio = [0.0; CONTEXT_SAMPLES + FRAME_SAMPLES];
        audio[..CONTEXT_SAMPLES].copy_from_slice(&self.context);
        audio[CONTEXT_SAMPLES..].copy_from_slice(pcm);
        let outputs = self.session.run(&[
            (
                "input",
                Tensor::F32 {
                    shape: &[1, audio.len()],
                    data: &audio,
                },
            ),
            (
                "state",
                Tensor::F32 {
                    shape: &STATE_SHAPE,
                    data: &self.state,
                },
            ),
            (
                "sr",
                Tensor::I64 {
                    shape: &[],
                    data: &[i64::from(SAMPLE_RATE)],
                },
            ),
        ])?;

        let [probability, state] = outputs.as_slice() else {
            return Err(invalid_output());
        };
        let probability = *probability.first().ok_or_else(invalid_output)?;
        if !(0.0..=1.0).contains(&probability)
            || state.len() != self.state.len()
            || !state.iter().all(|x| x.is_finite())
        {
            return Err(invalid_output());
        }
        self.state.copy_from_slice(state);
        self.context.copy_from_slice(&audio[FRAME_SAMPLES..]);
        Ok(f64::from(probability))
    }

    fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }
}

fn invalid_output() -> AsrError {
    AsrError::new("inference_failed", "Silero 推理输出格式无效。")
}
