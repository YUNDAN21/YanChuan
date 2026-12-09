//! Energy- and model-controlled recognition windows.

mod energy;
mod model;

pub use energy::EnergySegmenter;
pub use model::{EndpointOptions, ModelSegmenter};

const RATE: f64 = lc_asr_core::SAMPLE_RATE as f64;
