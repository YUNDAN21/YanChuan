//! Desktop service contracts and protocol-facing projections.
#[cfg(test)]
extern crate self as lc_service;

#[cfg(test)]
#[path = "../tests/e1_support/mod.rs"]
mod e1_support;

pub mod appearance;
pub mod caption_settings;
pub mod config;
pub mod dto;
pub mod endpoint_assets;
pub mod events;
pub mod facade;
pub mod models;
pub mod native_assets;
pub mod presentation;
mod recordings;
pub mod runtime;
mod service;
mod settings;
pub mod startup_trace;

pub use appearance::AppearanceSettings;
pub use caption_settings::CaptionSettings;
pub use config::{Configuration, MeetingSettings};
pub use dto::*;
pub use events::{EventObserver, ServiceEvent};
pub use facade::{ServiceFacade, SummaryCoordinatorHook};
pub use models::{DownloadProgress, ModelAssetDto, ModelDownload, ModelInventory, ModelSettings};
pub use service::{DesktopService, DesktopServiceOptions, MODEL_IDLE_UNLOAD_SECONDS};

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
        Self::new(error.code, error.message)
    }
}
