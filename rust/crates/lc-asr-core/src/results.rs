use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::Value;

/// Dictionary representation for transport and storage adapters. Struct fields
/// keep declaration order and sequences become JSON arrays.
pub trait Serializable: Serialize {
    fn to_dict(&self) -> Value {
        serde_json::to_value(self).expect("serialize ASR result")
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timing {
    pub decode_seconds: f64,
    pub queue_seconds: f64,
    pub load_seconds: f64,
    pub inference_seconds: f64,
    pub total_seconds: f64,
    pub rtf: f64,
}

impl Serializable for Timing {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecognitionResult {
    pub text: String,
    pub language: String,
    pub language_mode: String,
    pub duration_seconds: f64,
    pub silent: bool,
    pub model: String,
    pub backend: String,
    pub device: Option<String>,
    pub dtype: Option<String>,
    pub timing: Timing,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Serializable for RecognitionResult {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub id: u64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
    #[serde(default = "unknown_language")]
    pub language: String,
    #[serde(rename = "final", default = "default_final")]
    pub final_: bool,
    #[serde(default = "end_boundary")]
    pub boundary: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub inference_seconds: f64,
}

impl Segment {
    pub fn new(id: u64, start_seconds: f64, end_seconds: f64, text: impl Into<String>) -> Self {
        Self {
            id,
            start_seconds,
            end_seconds,
            text: text.into(),
            language: unknown_language(),
            final_: true,
            boundary: end_boundary(),
            revision: 0,
            inference_seconds: 0.0,
        }
    }
}

impl Serializable for Segment {}

fn unknown_language() -> String {
    "unknown".into()
}

fn default_final() -> bool {
    true
}

fn end_boundary() -> String {
    "end".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sentence {
    pub id: u64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
    pub segment_ids: Vec<u64>,
    pub boundary: String,
}

impl Serializable for Sentence {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptionResult {
    #[serde(flatten, deserialize_with = "deserialize_flattened_recognition")]
    pub recognition: RecognitionResult,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default)]
    pub semantic_sections: Vec<Sentence>,
    #[serde(default)]
    pub chunks_completed: u64,
}

impl Serializable for TranscriptionResult {}

fn deserialize_flattened_recognition<'de, D>(deserializer: D) -> Result<RecognitionResult, D::Error>
where
    D: Deserializer<'de>,
{
    // serde_json's arbitrary-precision numbers are buffered as maps by flatten.
    // Value restores them to numbers before the f64 fields are deserialized.
    let value = Value::deserialize(deserializer)?;
    RecognitionResult::deserialize(value).map_err(de::Error::custom)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileProgress {
    pub processed_seconds: f64,
    pub chunks_completed: u64,
    pub segment: Segment,
    #[serde(default)]
    pub semantic_sections: Vec<Sentence>,
}

impl Serializable for FileProgress {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamEventKind {
    Partial,
    Final,
    Sentence,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamEvent {
    pub kind: StreamEventKind,
    pub segment: Option<Segment>,
    pub sentence: Option<Sentence>,
}

impl Serializable for StreamEvent {}
