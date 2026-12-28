#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use lc_asr_core::{
    AsrError, AudioChunk, AudioChunks, AudioData, AudioSource, Cancellation, EngineState,
    EngineStatus, FileDecoder, Recognition, RecognitionEngine, Result, Segment, StreamEvent,
    StreamEventKind,
};
use lc_asr_pipeline::{PCMStream, Recognizer, RecognizerOptions};
use lc_pycompat::round_half_even_i64;

pub struct Call {
    pub audio: Vec<f32>,
    pub language: Option<String>,
    pub context: String,
}

pub struct Engine {
    pub info: Mutex<EngineStatus>,
    pub calls: Mutex<Vec<Call>>,
    pub text: &'static str,
    pub prompted: Option<&'static str>,
    pub keep_audio: bool,
    pub model_failure: Option<usize>,
}

impl Default for Engine {
    fn default() -> Self {
        let mut info = EngineStatus::new("memory-engine");
        info.backend = "test".into();
        Self {
            info: Mutex::new(info),
            calls: Mutex::new(Vec::new()),
            text: "完整句子。",
            prompted: None,
            keep_audio: true,
            model_failure: None,
        }
    }
}

impl RecognitionEngine for Engine {
    fn status(&self) -> EngineStatus {
        self.info.lock().unwrap().clone()
    }

    fn load(&self) -> Result<()> {
        let mut info = self.info.lock().unwrap();
        if info.state != EngineState::Ready {
            info.state = EngineState::Ready;
            info.load_count = 1;
            info.device = Some("test".into());
        }
        Ok(())
    }

    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<Recognition> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(Call {
            audio: if self.keep_audio {
                audio.samples().to_vec()
            } else {
                Vec::new()
            },
            language: language.map(str::to_owned),
            context: context.into(),
        });
        if self.model_failure == Some(calls.len()) {
            return Err(AsrError::new("inference_failed", "model failed"));
        }
        Ok(Recognition {
            text: if context.is_empty() {
                self.text
            } else {
                self.prompted.unwrap_or(self.text)
            }
            .into(),
            language: language.unwrap_or("Chinese").into(),
        })
    }
}

pub fn recognizer(engine: Arc<Engine>) -> Recognizer {
    Recognizer::new(engine, None, RecognizerOptions::default()).unwrap()
}

pub fn stream(api: &Recognizer) -> PCMStream<'_> {
    api.create_stream(None, "", None, None, None).unwrap()
}

pub fn pcm(parts: &[(f64, f32)]) -> Vec<f32> {
    parts
        .iter()
        .flat_map(|&(seconds, amplitude)| {
            std::iter::repeat_n(amplitude, round_half_even_i64(seconds * 16000.0) as usize)
        })
        .collect()
}

pub fn audio(samples: usize, amplitude: f32) -> AudioData {
    AudioData::from_pcm16k(vec![amplitude; samples], None).unwrap()
}

pub fn finals(events: &[StreamEvent]) -> Vec<&Segment> {
    events
        .iter()
        .filter(|event| event.kind == StreamEventKind::Final)
        .map(|event| event.segment.as_ref().unwrap())
        .collect()
}

/// In-memory audio with real chunk timing. The reader stays caller-owned.
pub struct MemoryDecoder(pub Vec<f32>);

impl FileDecoder for MemoryDecoder {
    fn chunks<'a>(&'a self, source: AudioSource<'a>, seconds: f64) -> AudioChunks<'a> {
        if let AudioSource::Reader(reader) = source {
            reader.seek(std::io::SeekFrom::Start(0)).unwrap();
        }
        let count = round_half_even_i64(seconds * 16000.0) as usize;
        Box::new(
            self.0
                .chunks(count)
                .enumerate()
                .map(move |(index, samples)| {
                    let begin = index * count;
                    let end = begin + samples.len();
                    Ok(AudioChunk {
                        start: begin as f64 / 16000.0,
                        end: end as f64 / 16000.0,
                        audio: AudioData::from_pcm16k(samples, None)?,
                        boundary: if end == self.0.len() {
                            "end"
                        } else {
                            "max_duration"
                        }
                        .into(),
                    })
                }),
        )
    }
}

#[derive(Default)]
pub struct Cancel(pub std::sync::atomic::AtomicBool);

impl Cancel {
    pub fn set(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

impl Cancellation for Cancel {
    fn is_set(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}
