//! Synchronous PCM streaming and shared inference for windows and files.

mod recognizer;
mod stream;
mod turns;

pub use recognizer::{
    ContextFilter, FileCursor, FileProgressCallback, PromptChange, Recognizer, RecognizerOptions,
    WindowContext, WindowContexts, WindowPlan, WindowPlans,
};
pub use stream::{MIN_WINDOW_SECONDS, PCMStream, StreamOptions};
