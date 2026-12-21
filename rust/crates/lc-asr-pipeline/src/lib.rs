//! Synchronous PCM streaming and shared inference for windows and files.

mod recognizer;
mod stream;

pub use recognizer::{FileCursor, FileProgressCallback, Recognizer, RecognizerOptions};
pub use stream::{MIN_WINDOW_SECONDS, PCMStream, StreamOptions};
