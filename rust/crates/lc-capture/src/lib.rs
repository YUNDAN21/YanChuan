//! Shared audio capture, recording and live recognition orchestration.

mod host;
mod mixer;
mod protocols;
mod recording;
mod session;
mod sources;
mod spool;
pub use sources::{AudioSource, SourceTimeline};
mod wasapi;

pub use host::{
    AudioHost, AudioInput, CallbackControl, Clock, ContinuityEvent, ContinuityStats, Device,
    DeviceKind, INPUT_TAIL, InputCallback, InputEvent, MonotonicClock, TimedInputCallback,
};
pub use mixer::{CapturedBlock, mix_samples, overlapping};
pub use protocols::{
    AudioSink, Backlog, Capture, CaptureState, CaptureStatus, ClosableCapture, SourceChange,
    StoppableCapture, SwitchableCapture,
};
pub use recording::{RecordingBacklog, RecordingReceiver, TrackSpool};
mod routed;
pub use session::{
    BACKLOG_MARGIN_SECONDS, SessionCallbacks, SessionLogLevel, SessionLogObserver, SessionRunner,
    SessionState, StopSignal,
};
pub use spool::PcmSpool;
pub use wasapi::{Recording, RecordingOptions, list_devices};
