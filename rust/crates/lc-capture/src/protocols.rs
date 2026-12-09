use std::io;
use std::sync::Arc;
use std::time::Duration;

use lc_asr_core::{AsrError, AudioData, Result};
use parking_lot::{Condvar, Mutex};

pub trait AudioSink: Send + Sync {
    fn duration(&self) -> f64;
    fn append(&self, samples: &[f32]) -> io::Result<()>;
    fn samples(&self, start: f64, end: f64) -> Result<Vec<f32>>;
    fn finish(&self) -> io::Result<()>;
}

pub trait Backlog: AudioSink {
    fn close(&self) -> io::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureState {
    Recording,
    Stopped,
    Error,
}

impl CaptureState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptureStatus {
    pub state: CaptureState,
    pub duration_seconds: f64,
    pub source: Option<String>,
    pub limit_seconds: Option<f64>,
    pub buffer_seconds: Option<f64>,
    pub buffered_blocks: usize,
    pub saved_audio: bool,
}

impl CaptureStatus {
    pub fn new(state: CaptureState, duration_seconds: f64) -> Self {
        Self {
            state,
            duration_seconds,
            source: None,
            limit_seconds: None,
            buffer_seconds: None,
            buffered_blocks: 0,
            saved_audio: false,
        }
    }
}

pub trait Capture: Send + Sync {
    fn start(&self) -> Result<()>;
    fn status(&self) -> CaptureStatus;
    fn heartbeat(&self);
    fn window(&self, start: f64, end: f64) -> Result<AudioData>;
    fn stop(&self) -> Result<()>;

    fn as_switchable(&self) -> Option<&dyn SwitchableCapture> {
        None
    }
    fn as_stoppable(&self) -> Option<&dyn StoppableCapture> {
        None
    }
    fn as_closable(&self) -> Option<&dyn ClosableCapture> {
        None
    }
}

pub trait SwitchableCapture: Send + Sync {
    fn set_source(&self, source: &str) -> Result<SourceChange>;
}

pub trait StoppableCapture: Send + Sync {
    fn request_stop(&self);
}

pub trait ClosableCapture: Send + Sync {
    fn close(&self) -> Result<()>;
}

#[derive(Debug)]
enum RequestState {
    Queued,
    Running,
    Cancelled,
    Completed(Result<String>),
}

impl RequestState {
    fn resolved(&self) -> bool {
        matches!(self, Self::Completed(_) | Self::Cancelled)
    }

    fn result(&self) -> Option<Result<String>> {
        match self {
            Self::Completed(result) => Some(result.clone()),
            Self::Cancelled => Some(Err(AsrError::new("cancelled", "已取消切换音源。"))),
            Self::Queued | Self::Running => None,
        }
    }
}

#[derive(Debug)]
struct Request {
    state: Mutex<RequestState>,
    changed: Condvar,
}

#[derive(Debug)]
pub struct SourceChange(Arc<Request>);

pub(crate) struct SourceCompletion(Arc<Request>);

impl SourceChange {
    pub(crate) fn pending() -> (Self, SourceCompletion) {
        let request = Arc::new(Request {
            state: Mutex::new(RequestState::Queued),
            changed: Condvar::new(),
        });
        (Self(request.clone()), SourceCompletion(request))
    }

    pub fn completed(result: Result<String>) -> Self {
        let (change, completion) = Self::pending();
        completion.complete(result);
        change
    }

    /// Cancel a request that has not started opening devices yet.
    pub fn cancel(&self) -> bool {
        let mut state = self.0.state.lock();
        match *state {
            RequestState::Queued => {
                *state = RequestState::Cancelled;
                self.0.changed.notify_all();
                true
            }
            RequestState::Cancelled => true,
            _ => false,
        }
    }

    pub fn wait(&self) -> Result<String> {
        let mut state = self.0.state.lock();
        self.0
            .changed
            .wait_while(&mut state, |state| !state.resolved());
        state.result().expect("request resolved")
    }

    /// A timeout leaves the request active and lets the caller wait again.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<String>> {
        let mut state = self.0.state.lock();
        self.0
            .changed
            .wait_while_for(&mut state, |state| !state.resolved(), timeout);
        state.result()
    }
}

impl SourceCompletion {
    pub(crate) fn begin(&self) -> bool {
        let mut state = self.0.state.lock();
        if matches!(*state, RequestState::Queued) {
            *state = RequestState::Running;
            true
        } else {
            false
        }
    }

    pub(crate) fn complete(self, result: Result<String>) {
        *self.0.state.lock() = RequestState::Completed(result);
        self.0.changed.notify_all();
    }
}

impl Drop for SourceCompletion {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        if !state.resolved() {
            *state =
                RequestState::Completed(Err(AsrError::new("capture_unavailable", "录音已结束")));
            self.0.changed.notify_all();
        }
    }
}

pub(crate) fn no_capture() -> AsrError {
    AsrError::new("capture_unavailable", "当前没有正在采集的音频")
}
