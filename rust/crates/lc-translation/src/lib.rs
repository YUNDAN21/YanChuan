//! Independent subtitle translation and scheduling interfaces.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

mod worker;

pub use worker::TranslationWorker;

pub trait Translator: Send + Sync {
    fn translate_cancellable(
        &self,
        text: &str,
        source: &str,
        target: &str,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<String, String> {
        self.translate(text, source, target)
    }

    fn translate(
        &self,
        text: &str,
        source_language: &str,
        target_language: &str,
    ) -> Result<String, String>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationUnit {
    pub key: String,
    pub text: String,
    pub start_seconds: f64,
    pub source_language: String,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationResult {
    pub key: String,
    pub source_text: String,
    pub text: String,
    pub target_language: String,
    pub start_seconds: f64,
    pub pending: bool,
    pub state: String,
    pub error: String,
    pub generation: i64,
}

pub type TranslationObserver = dyn Fn(TranslationResult) + Send + Sync;

pub struct TranslationWorkerOptions {
    pub queue_limit: usize,
    pub debounce: Duration,
    pub clock: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl Default for TranslationWorkerOptions {
    fn default() -> Self {
        Self {
            queue_limit: 32,
            debounce: Duration::from_millis(700),
            clock: Arc::new(Instant::now),
        }
    }
}
