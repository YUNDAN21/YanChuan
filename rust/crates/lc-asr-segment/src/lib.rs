//! Energy- and model-controlled recognition windows.

mod energy;
mod model;
mod speaker;

pub use energy::EnergySegmenter;
pub use model::{EndpointOptions, ModelSegmenter};
pub use speaker::{
    CHANGE_HOP, CHANGE_WINDOW, LONG_TURN, SpeakerFeatures, SpeakerTracker, TurnPause, first_change,
};

const RATE: f64 = lc_asr_core::SAMPLE_RATE as f64;
