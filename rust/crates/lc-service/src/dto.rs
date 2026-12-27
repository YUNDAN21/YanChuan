use std::collections::BTreeMap;
use std::path::PathBuf;

use lc_meetings::store::{MeetingMetadata, MeetingSummary, SummaryErrorEntry, TranscriptEntry};
use serde::{Deserialize, Serialize};

use crate::Configuration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceDto {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub default: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InputSelection {
    pub source: String,
    pub microphone_id: Option<String>,
    pub system_id: Option<String>,
    pub language: String,
}

impl Default for InputSelection {
    fn default() -> Self {
        Self {
            source: "system".into(),
            microphone_id: None,
            system_id: None,
            language: "auto".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartSession {
    pub mode: String,
    pub title: String,
    pub selection: InputSelection,
    pub file: Option<PathBuf>,
    pub resume: Option<ResumeFile>,
    /// Omitted: disabled. Empty list: anonymous groups without a roster.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participants: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeFile {
    pub meeting_id: String,
    pub committed_chunks: i64,
}

impl Default for StartSession {
    fn default() -> Self {
        Self {
            mode: "meeting".into(),
            title: String::new(),
            selection: InputSelection::default(),
            file: None,
            resume: None,
            participants: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartedSession {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSourceState {
    pub source: String,
    pub requested_source: Option<String>,
    pub switching: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSourceCompletion {
    pub source: String,
    pub requested_source: Option<String>,
    pub switching: bool,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingData {
    #[serde(serialize_with = "lc_meetings::path::serialize")]
    pub directory: PathBuf,
    pub metadata: MeetingMetadata,
    pub entries: Vec<TranscriptEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speakers: Option<lc_meetings::store::Speakers>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<std::collections::BTreeMap<i64, lc_meetings::store::EditState>>,
    pub summaries: Vec<MeetingSummary>,
    pub summary_errors: Vec<SummaryErrorEntry>,
    pub export_error: String,
    #[serde(serialize_with = "lc_meetings::path::serialize_optional")]
    pub recording_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingRecordingInfo {
    pub meeting_id: String,
    #[serde(serialize_with = "lc_meetings::path::serialize_optional")]
    pub recording_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedMeeting {
    pub id: String,
    pub title: String,
    #[serde(serialize_with = "lc_meetings::path::serialize")]
    pub directory: PathBuf,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingContent {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportStatus {
    pub success: bool,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptionEntry {
    pub key: String,
    pub text: String,
    pub start_seconds: f64,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptionUpdate {
    pub confirmed: Vec<CaptionEntry>,
    pub pending: Option<CaptionEntry>,
}

pub use lc_translation::{TranslationResult, TranslationUnit};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub sequence: i64,
    pub session_id: Option<String>,
    pub state: String,
    pub mode: String,
    pub active: bool,
    pub audio_source: AudioSourceState,
    pub summary_busy: bool,
    pub summary_state: String,
    pub meeting: Option<MeetingData>,
    pub captions: Vec<CaptionEntry>,
    pub pending: Option<CaptionEntry>,
    pub translation_units: Vec<TranslationUnit>,
    pub translations: Vec<TranslationResult>,
    pub translation_state: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: i64,
    pub configuration: Configuration,
    pub snapshot: Snapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingRetentionPreview {
    pub token: String,
    pub deletion_count: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureModels {
    pub selected_model: String,
    #[serde(default = "huggingface")]
    pub source: String,
    pub directory: Option<PathBuf>,
    pub model_file: Option<PathBuf>,
    pub device: Option<String>,
}

fn huggingface() -> String {
    "huggingface".into()
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryApiModels {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "chat_completions")]
    pub protocol: String,
}

fn chat_completions() -> String {
    "chat_completions".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureChat {
    pub api_profile_id: Option<String>,
    pub context_tokens: Option<i64>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleSplit {
    pub text: String,
    pub width: f64,
    #[serde(default)]
    pub glyph_widths: BTreeMap<char, f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub closed: bool,
}
