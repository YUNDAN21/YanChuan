//! Silent verification input for the service's capture factory.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lc_asr_core::{
    AsrError, AudioData, AudioSource, FileDecoder, Result, SAMPLE_RATE, validated_pcm,
};
use lc_capture::{Capture, CaptureState, CaptureStatus, RecordingReceiver};
use lc_pycompat::round_half_even;

mod paced;
pub use paced::{PacedFile, PacedFileCapture};

/// Decoded PCM is shared across session runners. E2 supplies the decoder and can
/// pass each meeting's recording receiver when replacing the device capture.
#[derive(Clone)]
pub struct FilePcm(Arc<[f32]>);

impl FilePcm {
    pub fn decode(path: &Path, decoder: &dyn FileDecoder) -> Result<Self> {
        let mut samples = Vec::new();
        for chunk in decoder.chunks(AudioSource::Path(path), 20.0) {
            samples.extend(chunk?.audio.into_samples());
        }
        validated_pcm(&samples, false)?;
        Ok(Self(samples.into()))
    }

    pub fn capture(&self, recording: Option<Arc<dyn RecordingReceiver>>) -> Arc<dyn Capture> {
        Arc::new(FileCapture {
            samples: self.0.clone(),
            recording,
            started: AtomicBool::new(false),
        })
    }
}

struct FileCapture {
    samples: Arc<[f32]>,
    recording: Option<Arc<dyn RecordingReceiver>>,
    started: AtomicBool,
}

impl FileCapture {
    fn index(&self, seconds: f64) -> Result<usize> {
        let frame = round_half_even(seconds * f64::from(SAMPLE_RATE));
        if !frame.is_finite() {
            return Err(AsrError::new("invalid_audio_window", "音频窗口无效。"));
        }
        let len = self.samples.len();
        Ok(if frame < 0.0 {
            len.saturating_sub((-frame) as usize)
        } else {
            (frame as usize).min(len)
        })
    }
}

impl Capture for FileCapture {
    fn start(&self) -> Result<()> {
        if let Some(recording) = &self.recording
            && !self.started.swap(true, Ordering::AcqRel)
        {
            for samples in self.samples.chunks(SAMPLE_RATE as usize) {
                if recording.append_pcm(&recording_bytes(samples)).is_err() {
                    // The service's recording receiver owns error reporting and WAV finalization.
                    break;
                }
            }
        }
        Ok(())
    }

    fn status(&self) -> CaptureStatus {
        CaptureStatus::new(
            CaptureState::Stopped,
            self.samples.len() as f64 / f64::from(SAMPLE_RATE),
        )
    }

    fn heartbeat(&self) {}

    fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        let start = self.index(start)?;
        let end = self.index(end)?.max(start);
        AudioData::from_pcm16k(self.samples[start..end].to_vec(), None)
    }

    fn stop(&self) -> Result<()> {
        Ok(())
    }
}

fn recording_bytes(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| ((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect()
}
