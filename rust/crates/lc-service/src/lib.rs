//! Desktop service contracts and protocol-facing projections.
#[cfg(test)]
extern crate self as lc_service;

#[cfg(test)]
#[path = "../tests/e1_support/mod.rs"]
mod e1_support;

pub mod agent_queries;
pub mod appearance;
pub mod caption_settings;
pub mod chat;
pub mod config;
pub mod dto;
pub mod endpoint_assets;
pub mod events;
pub mod facade;
mod file_input;
pub mod lexicon;
mod media;
pub mod models;
pub mod native_assets;
pub mod notes;
pub mod presentation;
mod recordings;
mod tracks;
pub mod runtime;
mod service;
mod session_projection;
mod settings;
pub mod startup_trace;
pub mod summaries;
pub mod translation;

pub use appearance::AppearanceSettings;
pub use caption_settings::CaptionSettings;
pub use config::{Configuration, MeetingSettings};
pub use dto::*;
pub use events::{EventObserver, ServiceEvent};
pub use facade::ServiceFacade;
pub use models::{DownloadProgress, ModelAssetDto, ModelDownload, ModelInventory, ModelSettings};
pub use service::{
    DesktopService, DesktopServiceBuilder, DesktopServiceFactories, DesktopServiceOptions,
    MODEL_IDLE_UNLOAD_SECONDS,
};
pub use summaries::SummaryManager;

pub type Result<T> = std::result::Result<T, ServiceError>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}

impl ServiceError {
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

impl From<lc_asr_core::AsrError> for ServiceError {
    fn from(error: lc_asr_core::AsrError) -> Self {
        Self::new(error.code, error.message)
    }
}

impl From<lc_meetings::MeetingError> for ServiceError {
    fn from(error: lc_meetings::MeetingError) -> Self {
        let code = match error.code.as_str() {
            "cancelled" | "not_implemented" => error.code,
            _ => "request_failed".into(),
        };
        Self {
            code,
            message: error.message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ServiceError;
    use lc_meetings::MeetingError;

    #[test]
    fn meeting_errors_keep_the_message_and_use_service_codes() {
        for (internal, exposed) in [
            ("summary_error", "request_failed"),
            ("agent_error", "request_failed"),
            ("request_failed", "request_failed"),
            ("http_timeout", "request_failed"),
            ("cancelled", "cancelled"),
            ("not_implemented", "not_implemented"),
        ] {
            let message = "请求失败，请重试。";
            let error = ServiceError::from(MeetingError::new(internal, message));
            assert_eq!(error, ServiceError::new(exposed, message), "{internal}");
        }
    }
}
