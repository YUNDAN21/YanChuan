use std::io::{Read, Seek};
use std::path::Path;

use crate::{
    AudioData, EngineStatus, Recognition, RecognitionResult, Result, SAMPLE_RATE, Segment,
    Sentence, StartupObserver, StreamEvent,
};

pub trait RecognitionEngine: Send + Sync {
    /// Return the latest snapshot without waiting for active inference.
    fn status(&self) -> EngineStatus;
    fn load(&self) -> Result<()>;
    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<Recognition>;

    /// Override for engines that own persistent resources.
    fn close(&self) -> Result<()> {
        Ok(())
    }

    /// Override when the runtime provides dedicated warmup. The default
    /// matches Recognizer.prepare's fallback and discards the synthetic result.
    fn warmup(&self) -> Result<()> {
        let audio = AudioData::from_pcm16k(vec![0.0; SAMPLE_RATE as usize], None)?;
        self.recognize(&audio, None, "").map(|_| ())
    }
}

/// Recurrent detector state belongs to a single stream.
pub trait SpeechDetector: Send {
    fn frame_samples(&self) -> usize;
    fn probability(&mut self, pcm: &[f32]) -> Result<f64>;
    fn reset(&mut self);
}

/// Endpoint detector sessions may be shared by multiple streams.
pub trait EndpointDetector: Send + Sync {
    fn context_samples(&self) -> usize;
    fn probability(&self, pcm: &[f32]) -> Result<f64>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub segment_id: u64,
    pub start: f64,
    pub end: f64,
    pub final_: bool,
    pub boundary: String,
}

impl Window {
    pub fn new(segment_id: u64, start: f64, end: f64, final_: bool) -> Self {
        Self {
            segment_id,
            start,
            end,
            final_,
            boundary: "partial".into(),
        }
    }
}

pub trait WindowRecognizer: Send + Sync {
    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<RecognitionResult>;

    /// Streaming adapters may skip optional work on a provisional window.
    fn recognize_revision(
        &self,
        id: u64,
        final_: bool,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<RecognitionResult> {
        let _ = final_;
        self.recognize_window(id, audio, language, context)
    }

    /// The same id identifies partial revisions and the final audio window.
    /// Engines without window-specific settings keep their original behavior.
    fn recognize_window(
        &self,
        _id: u64,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<RecognitionResult> {
        self.recognize(audio, language, context)
    }
}

pub trait WindowSegmenter: Send {
    fn start(&self) -> Option<f64>;
    fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>>;
    fn partial(&mut self, end: f64) -> Option<Window>;
    fn flush(&mut self, end: f64) -> Option<Window>;
    /// Allow detectors to report a failure while processing a short final frame.
    fn try_flush(&mut self, end: f64) -> Result<Option<Window>> {
        Ok(self.flush(end))
    }

    /// Optional diarization mode. Prefer a clear pause over a longer turn.
    fn prefer_pauses(&mut self) {}

    /// Audio retention while no window is open. Stateful segmenters may need
    /// additional lookback to account for frames that straddle feeds.
    fn lookback_seconds(&self) -> f64 {
        0.2
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}

pub trait SentenceGrouper: Send {
    fn add(&mut self, segment: Segment) -> Vec<Sentence>;
    fn flush(&mut self) -> Vec<Sentence>;
}

pub trait Cancellation: Send + Sync {
    fn is_set(&self) -> bool;
}

pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek + ?Sized> ReadSeek for T {}

pub enum AudioSource<'a> {
    Path(&'a Path),
    Reader(&'a mut dyn ReadSeek),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub start: f64,
    pub end: f64,
    pub audio: AudioData,
    pub boundary: String,
}

pub type AudioChunks<'a> = Box<dyn Iterator<Item = Result<AudioChunk>> + 'a>;

pub trait FileDecoder: Send + Sync {
    /// Lazily decode bounded chunks. Supplied handles stay caller-owned.
    fn chunks<'a>(&'a self, source: AudioSource<'a>, chunk_seconds: f64) -> AudioChunks<'a>;
}

pub trait LiveRecognizer: Send + Sync {
    fn prepare(&self, observer: Option<&StartupObserver<'_>>) -> Result<()>;
    fn create_stream(
        &self,
        language: Option<&str>,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>>;

    /// Existing recognizers without prompt support keep their original behavior.
    fn create_stream_with_context(
        &self,
        language: Option<&str>,
        _context: &str,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>> {
        self.create_stream(language, segmenter)
    }
}

/// Final windows only. On resume, replayed audio rebuilds session-local
/// acoustic state without decoding text or publishing prior entries.
pub type TurnObserver = dyn Fn(u64, &[f32], bool) + Send + Sync;

/// An independent synchronous stream consumed by one caller at a time.
pub trait EventStream: Send {
    fn observe_turns(&mut self, _observer: std::sync::Arc<TurnObserver>) {}
    fn feed(&mut self, samples: &[f32], emit_partial: bool) -> Result<Vec<StreamEvent>>;
    fn finish(&mut self) -> Result<Vec<StreamEvent>>;
    fn cancel(&mut self) -> Result<()>;
    fn closed(&self) -> bool;
}
