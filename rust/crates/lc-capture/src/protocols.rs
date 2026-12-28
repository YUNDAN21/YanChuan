use std::io;
use std::sync::Arc;
use std::time::Duration;

use lc_asr_core::{AsrError, AudioData, Result};
use parking_lot::{Condvar, Mutex};

pub trait AudioSink: Send + Sync {
    fn saves_tracks(&self) -> bool {
        false
    }
    fn append_tracks(&self, _mic: &[f32], _system: &[f32]) -> io::Result<()> {
        Err(io::Error::other("该接收器不支持双路录音"))
    }
    fn tracks(&self, _start: f64, _end: f64) -> Result<[Vec<f32>; 2]> {
        Err(AsrError::new("capture_backlog", "无法读取两路音频。"))
    }
    fn duration(&self) -> f64;
    fn append(&self, samples: &[f32]) -> io::Result<()>;
    fn samples(&self, start: f64, end: f64) -> Result<Vec<f32>>;
    fn finish(&self) -> io::Result<()>;
}

pub trait Backlog: AudioSink {
    /// Release only data strictly before this absolute session position.
    fn release_before(&self, _seconds: f64) {}
    fn failed(&self) -> bool {
        false
    }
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
    fn has_tracks(&self) -> bool {
        false
    }
    fn track_window(&self, _start: f64, _end: f64) -> Result<[Vec<f32>; 2]> {
        Err(AsrError::new("capture_backlog", "无法读取两路音频。"))
    }
    /// Optional per-session evidence, installed before starting a live capture.
    fn observe_sources(&self, _timeline: Arc<crate::SourceTimeline>) {}
    fn start(&self) -> Result<()>;
    fn status(&self) -> CaptureStatus;
    fn heartbeat(&self);
    fn consumed_through(&self, _seconds: f64) {}
    /// Absolute end of the successfully stored prefix, even after a failed write.
    fn backlog_end(&self) -> f64 {
        0.0
    }
    /// Cumulative packet diagnostics for microphone and system sound, in that order.
    fn continuity(&self) -> [crate::ContinuityStats; 2] {
        Default::default()
    }
    /// A snapshot, including cumulative anomaly counts when available.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
    fn interruption(&self) -> Option<AsrError> {
        None
    }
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

type SourceCallback = Box<dyn FnOnce(Result<String>) + Send>;

struct PendingSource {
    state: RequestState,
    callback: Option<SourceCallback>,
}

struct Request {
    pending: Mutex<PendingSource>,
    changed: Condvar,
}

pub struct SourceChange(Arc<Request>);

impl std::fmt::Debug for SourceChange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("SourceChange")
            .field(&self.0.pending.lock().state)
            .finish()
    }
}

pub(crate) struct SourceCompletion(Arc<Request>);

impl SourceChange {
    pub(crate) fn pending() -> (Self, SourceCompletion) {
        let request = Arc::new(Request {
            pending: Mutex::new(PendingSource {
                state: RequestState::Queued,
                callback: None,
            }),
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
        let mut pending = self.0.pending.lock();
        match pending.state {
            RequestState::Queued => {
                pending.state = RequestState::Cancelled;
                self.0.changed.notify_all();
                let callback = pending.callback.take();
                let result = pending.state.result().expect("request cancelled");
                drop(pending);
                if let Some(callback) = callback {
                    callback(result);
                }
                true
            }
            RequestState::Cancelled => true,
            _ => false,
        }
    }

    /// Deliver exactly one outcome outside the request lock. An already resolved
    /// outcome is delivered on the caller's thread before this method returns.
    pub fn on_complete(self, callback: impl FnOnce(Result<String>) + Send + 'static) {
        let mut pending = self.0.pending.lock();
        if let Some(result) = pending.state.result() {
            drop(pending);
            callback(result);
        } else {
            pending.callback = Some(Box::new(callback));
        }
    }

    pub fn wait(&self) -> Result<String> {
        let mut pending = self.0.pending.lock();
        self.0
            .changed
            .wait_while(&mut pending, |pending| !pending.state.resolved());
        pending.state.result().expect("request resolved")
    }

    /// A timeout leaves the request active and lets the caller wait again.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<String>> {
        let mut pending = self.0.pending.lock();
        self.0
            .changed
            .wait_while_for(&mut pending, |pending| !pending.state.resolved(), timeout);
        pending.state.result()
    }
}

impl SourceCompletion {
    pub(crate) fn begin(&self) -> bool {
        let mut pending = self.0.pending.lock();
        if matches!(pending.state, RequestState::Queued) {
            pending.state = RequestState::Running;
            true
        } else {
            false
        }
    }

    pub(crate) fn complete(self, result: Result<String>) {
        self.resolve(result);
    }

    fn resolve(&self, result: Result<String>) {
        let mut pending = self.0.pending.lock();
        if pending.state.resolved() {
            return;
        }
        pending.state = RequestState::Completed(result.clone());
        self.0.changed.notify_all();
        let callback = pending.callback.take();
        drop(pending);
        if let Some(callback) = callback {
            // Observer code must not interrupt the capture owner's cleanup.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(result)));
        }
    }
}

impl Drop for SourceCompletion {
    fn drop(&mut self) {
        self.resolve(Err(AsrError::new("capture_unavailable", "录音已结束")));
    }
}

pub(crate) fn no_capture() -> AsrError {
    AsrError::new("capture_unavailable", "当前没有正在采集的音频")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observe_unlocked(change: SourceChange) -> Arc<Mutex<Vec<Result<String>>>> {
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let captured = outcomes.clone();
        let request = change.0.clone();
        change.on_complete(move |result| {
            {
                let pending = request
                    .pending
                    .try_lock()
                    .expect("callback must run outside the request lock");
                assert_eq!(pending.state.result().as_ref(), Some(&result));
            }
            captured.lock().push(result);
        });
        outcomes
    }

    #[test]
    fn source_callback_runs_immediately_for_a_completed_request() {
        let outcomes = observe_unlocked(SourceChange::completed(Ok("both".into())));
        assert_eq!(*outcomes.lock(), [Ok("both".into())]);
    }

    #[test]
    fn source_callback_runs_once_on_completion() {
        let (change, owner) = SourceChange::pending();
        let outcomes = observe_unlocked(change);
        assert!(outcomes.lock().is_empty());
        assert!(owner.begin());
        owner.complete(Ok("microphone".into()));
        assert_eq!(*outcomes.lock(), [Ok("microphone".into())]);
    }

    #[test]
    fn source_callback_runs_once_on_cancellation_before_owner_exit() {
        let (change, owner) = SourceChange::pending();
        let cancel = SourceChange(change.0.clone());
        let outcomes = observe_unlocked(change);
        assert!(cancel.cancel());
        assert!(cancel.cancel());
        assert!(!owner.begin());
        owner.complete(Ok("system".into()));
        let cancelled = Err(AsrError::new("cancelled", "已取消切换音源。"));
        assert_eq!(outcomes.lock().as_slice(), std::slice::from_ref(&cancelled));
        assert_eq!(cancel.wait(), cancelled);
    }

    #[test]
    fn source_callback_runs_once_when_owner_exits() {
        let (change, owner) = SourceChange::pending();
        let outcomes = observe_unlocked(change);
        assert!(owner.begin());
        drop(owner);
        assert_eq!(
            *outcomes.lock(),
            [Err(AsrError::new("capture_unavailable", "录音已结束"))]
        );
    }

    #[test]
    fn source_callback_can_register_while_owner_completes() {
        let (change, owner) = SourceChange::pending();
        let (send, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || owner.complete(Ok("system".into())));
            change.on_complete(move |result| send.send(result).unwrap());
        });
        let results: Vec<_> = received.into_iter().collect();
        assert_eq!(results, [Ok("system".into())]);
    }
}
