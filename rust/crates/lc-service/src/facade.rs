use std::path::Path;

use lc_meetings::store::{MeetingListItem, MeetingMetadata};
use lc_meetings::{ApiProfile, PromptTemplate};
use serde_json::{Map, Value};

use crate::{
    AudioSourceState, CaptionSettings, Configuration, ConfigureChat, ConfigureModels,
    DeletedMeeting, DeviceDto, ExportStatus, MeetingContent, MeetingData, ModelDownload,
    ModelInventory, QueryApiModels, RecordingRetentionPreview, Result, ServiceError, Snapshot,
    StartSession, StartedSession, SubtitleSplit,
};

/// Application methods used by the JSONL adapter. Unit results map to wire true
/// or, for close, to the shutdown object.
pub trait ServiceFacade: Send + Sync {
    fn configuration(&self) -> Result<Configuration> {
        Err(ServiceError::not_implemented())
    }

    fn snapshot(&self) -> Result<Snapshot> {
        Err(ServiceError::not_implemented())
    }

    fn devices(&self) -> Result<Vec<DeviceDto>> {
        Err(ServiceError::not_implemented())
    }

    fn start(&self, _request: StartSession) -> Result<StartedSession> {
        Err(ServiceError::not_implemented())
    }

    fn set_source(&self, _source: &str, _session_id: Option<&str>) -> Result<AudioSourceState> {
        Err(ServiceError::not_implemented())
    }

    fn stop(&self, _cancel: bool) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    /// Targeted controls can bypass serialized storage commands. Never fall back to
    /// an unconditional stop/cancel when a caller supplied a stale identity.
    fn stop_session(&self, _session_id: &str, _cancel: bool) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn chat_cancel_request(&self, _meeting_id: &str, _request_id: &str) -> Result<bool> {
        Err(ServiceError::not_implemented())
    }

    fn check_meeting_id(&self, _meeting_id: &str) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn list_meetings(&self) -> Result<Vec<MeetingListItem>> {
        Err(ServiceError::not_implemented())
    }

    fn open_meeting(&self, _directory: &Path) -> Result<MeetingData> {
        Err(ServiceError::not_implemented())
    }

    fn review_text(
        &self,
        _meeting_id: &str,
        _entry_id: i64,
    ) -> Result<lc_meetings::store::TextReview> {
        Err(ServiceError::not_implemented())
    }

    fn edit_text(
        &self,
        _meeting_id: &str,
        _edit: lc_meetings::store::TextEdit,
    ) -> Result<lc_meetings::store::EditedText> {
        Err(ServiceError::not_implemented())
    }

    fn transcript_segments(
        &self,
        _meeting_id: &str,
        _entry: Option<i64>,
        _edit: Option<lc_meetings::store::SegmentEdit>,
    ) -> Result<serde_json::Value> {
        Err(ServiceError::not_implemented())
    }

    fn recording_track(
        &self,
        id: &str,
        offset: u64,
        length: u64,
        _track: &str,
    ) -> Result<serde_json::Value> {
        self.recording_range(id, offset, length)
    }
    fn recording_range(
        &self,
        _meeting_id: &str,
        _offset: u64,
        _length: u64,
    ) -> Result<serde_json::Value> {
        Err(ServiceError::not_implemented())
    }

    fn voice_action(
        &self,
        _method: &str,
        _params: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<serde_json::Value> {
        Err(ServiceError::not_implemented())
    }

    fn update_speakers(
        &self,
        _meeting_id: &str,
        _edit: lc_meetings::store::SpeakerEdit,
    ) -> Result<lc_meetings::store::Speakers> {
        Err(ServiceError::not_implemented())
    }

    fn rename_meeting(&self, _title: &str) -> Result<MeetingMetadata> {
        Err(ServiceError::not_implemented())
    }

    fn delete_meeting(&self, _directory: &Path) -> Result<DeletedMeeting> {
        Err(ServiceError::not_implemented())
    }

    fn meeting_content(&self, _kind: &str) -> Result<MeetingContent> {
        Err(ServiceError::not_implemented())
    }

    fn export_meeting(&self) -> Result<ExportStatus> {
        Err(ServiceError::not_implemented())
    }

    fn configure_schedule(&self, _minutes: i64, _automatic: bool) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn preview_recording_retention(
        &self,
        _mode: &str,
        _count: i64,
    ) -> Result<RecordingRetentionPreview> {
        Err(ServiceError::not_implemented())
    }

    fn configure_recording_quality(
        &self,
        mode: &str,
        count: i64,
        confirmation: Option<&str>,
        _kbps: Option<u32>,
    ) -> Result<Configuration> {
        self.configure_recording_retention(mode, count, confirmation)
    }
    fn configure_recording_retention(
        &self,
        _mode: &str,
        _count: i64,
        _confirmation: Option<&str>,
    ) -> Result<Configuration> {
        Err(ServiceError::not_implemented())
    }

    fn model_inventory(&self) -> Result<ModelInventory> {
        Err(ServiceError::not_implemented())
    }

    fn configure_models(&self, _request: ConfigureModels) -> Result<ModelInventory> {
        Err(ServiceError::not_implemented())
    }

    fn configure_ready_models(&self, _request: ConfigureModels) -> Result<ModelInventory> {
        Err(ServiceError::not_implemented())
    }

    fn download_selection(&self, _request: ConfigureModels) -> Result<ModelDownload> {
        Err(ServiceError::not_implemented())
    }
    fn download_models(&self) -> Result<ModelDownload> {
        Err(ServiceError::not_implemented())
    }

    fn cancel_download(&self, _target: &str, _generation: u64) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn cancel_models(&self) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn set_api_profiles(&self, _profiles: Vec<ApiProfile>, _selected_id: &str) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn select_api_profile(&self, _id: &str) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn api_models(&self, _request: QueryApiModels) -> Result<Vec<String>> {
        Err(ServiceError::not_implemented())
    }

    /// Close model-list query admission and cancel in-flight model-list I/O.
    /// Called before waiting for query workers when the transport exits.
    fn cancel_api_queries(&self) {}

    fn set_templates(&self, _templates: Vec<PromptTemplate>, _selected_id: &str) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn default_templates(&self) -> Result<Vec<PromptTemplate>> {
        Err(ServiceError::not_implemented())
    }

    fn set_appearance(&self, _mode: &str) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn lexicon(&self) -> Result<crate::lexicon::Lexicon> {
        Err(ServiceError::not_implemented())
    }

    fn save_lexicon(&self, _settings: crate::lexicon::Lexicon) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn lexicon_book(&self) -> Result<crate::lexicon::LexiconBook> {
        Err(ServiceError::not_implemented())
    }

    fn save_lexicon_book(
        &self,
        _book: crate::lexicon::LexiconBook,
    ) -> Result<crate::lexicon::LexiconBook> {
        Err(ServiceError::not_implemented())
    }

    fn corrections(
        &self,
        _meeting_id: Option<&str>,
    ) -> Result<Vec<lc_meetings::store::TextCorrection>> {
        Err(ServiceError::not_implemented())
    }

    fn configure_window(&self, _close_to_tray: bool) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn configure_captions(&self, _settings: CaptionSettings) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn watch_captions(&self, _enabled: bool) -> Result<bool> {
        Err(ServiceError::not_implemented())
    }

    fn configure_chat(&self, _request: ConfigureChat) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    fn summary_request(&self) -> Result<bool> {
        Err(ServiceError::not_implemented())
    }

    fn chat_list(&self) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn chat_usage(&self, _question: &Value) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn chat_send(&self, _question: &Value) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn chat_compress(&self, _meeting_id: &Value) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn chat_context_reset(&self, _meeting_id: &Value) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn chat_cancel(&self, _request_id: &Value) -> Result<bool> {
        Err(ServiceError::not_implemented())
    }

    fn agent_version(&self, _connection: &Value, _executable: &Value) -> Result<String> {
        Err(ServiceError::not_implemented())
    }

    fn agent_catalog(
        &self,
        _connection: &Value,
        _executable: &Value,
        _include_models: &Value,
    ) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn note_call(&self, _action: &str, _params: &Map<String, Value>) -> Result<Value> {
        Err(ServiceError::not_implemented())
    }

    fn split_subtitle(&self, _request: SubtitleSplit) -> Result<Vec<String>> {
        Err(ServiceError::not_implemented())
    }

    fn close(&self) -> Result<()> {
        Err(ServiceError::not_implemented())
    }

    /// Redact configured credentials from a diagnostic before it crosses the wire.
    fn redact(&self, message: &str) -> String;
}
