//! Meeting persistence, recording, settings, and HTTP contracts.
pub mod agent_catalog;
pub mod agent_process;
pub mod agent_wire;
pub mod answer_preview;
pub mod chat;
pub mod chat_context;
pub mod client;
pub mod deletion;
pub mod http_transport;
pub mod local_agent;
pub mod meeting_agent;
pub mod meeting_reference;
pub mod model_catalog;
pub mod notes;
pub mod ownership;
pub mod path;
pub mod profiles;
pub mod prompts;
pub mod protocols;
pub mod recordings;
pub mod store;
pub mod templates;
mod unicode_data;
#[cfg(windows)]
mod winhttp;
pub mod worker;

pub use profiles::ApiProfile;
pub use protocols::validate_api_url;
pub use store::{MeetingStore, MeetingSummary, TranscriptEntry};
pub use templates::PromptTemplate;

pub type Result<T> = std::result::Result<T, MeetingError>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct MeetingError {
    pub code: String,
    pub message: String,
}

impl MeetingError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn request_failed(message: impl Into<String>) -> Self {
        Self::new("request_failed", message)
    }

    pub fn not_implemented() -> Self {
        Self::new("not_implemented", "此接口将在第 3 步实现")
    }
}
