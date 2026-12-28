//! CrispASR 0.8.45 and LiveCaptions ABI 1 for Qwen3-ASR.

pub mod gguf_model;
pub mod native_binding;
pub mod native_options;
pub mod native_qwen;

#[cfg(windows)]
mod windows;

pub use gguf_model::{QwenGgufMetadata, inspect_qwen_gguf};
pub use native_binding::{NativeBinding, NativeDevice, RUNTIME_VERSION, suppress_error_dialogs};
pub use native_options::NativeQwenOptions;
pub use native_qwen::NativeQwenEngine;

#[cfg(all(test, windows))]
#[path = "../tests/support/test_dir.rs"]
mod test_support;
