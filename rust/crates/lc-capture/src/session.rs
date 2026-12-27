use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, TryRecvError, bounded};
use lc_asr_core::{
    AsrError, Cancellation, LiveRecognizer, Result, SAMPLE_RATE, StartupObserver, StartupTimer,
    StreamEvent, WindowSegmenter,
};
use lc_pycompat::round_half_even_i64;
use parking_lot::{Condvar, Mutex};

use crate::protocols::no_capture;
use crate::{Capture, CaptureState, SourceChange};

pub const BACKLOG_MARGIN_SECONDS: f64 = 5.0;
const LAG_LOG_INTERVAL: Duration = Duration::from_secs(60);
const CONTROL_INTERVAL: Duration = Duration::from_millis(20);
const SESSION_INTERVAL: Duration = Duration::from_millis(50);
const SPOOL_WARNING: &str = concat!(
    "识别速度跟不上实时录音，字幕会延后显示。音频已暂存，",
    "停止录音后会继续识别完剩余部分。"
);

/// A one-way stop signal that can interrupt the session's idle wait.
#[derive(Default)]
pub struct StopSignal {
    stopped: Mutex<bool>,
    changed: Condvar,
}

impl StopSignal {
    pub fn set(&self) {
        *self.stopped.lock() = true;
        self.changed.notify_all();
    }

    fn wait(&self, duration: Duration) {
        self.changed
            .wait_while_for(&mut self.stopped.lock(), |stopped| !*stopped, duration);
    }
}

impl Cancellation for StopSignal {
    fn is_set(&self) -> bool {
        *self.stopped.lock()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Preparing,
    Recording,
    Draining,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Recording => "recording",
            Self::Draining => "draining",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLogLevel {
    Info,
    Warning,
}

pub type SessionLogObserver<'a> = dyn FnMut(SessionLogLevel, &str) + 'a;

pub struct SessionCallbacks<'a> {
    pub on_events: &'a mut dyn FnMut(Vec<StreamEvent>),
    pub on_state: &'a mut dyn FnMut(SessionState),
    pub on_progress: Option<&'a StartupObserver<'a>>,
    pub on_warning: Option<&'a mut dyn FnMut(&str)>,
    pub on_log: Option<&'a mut SessionLogObserver<'a>>,
    pub sources: Option<Arc<crate::SourceTimeline>>,
    pub on_turn: Option<Arc<lc_asr_core::TurnObserver>>,
}

impl<'a> SessionCallbacks<'a> {
    pub fn new(
        on_events: &'a mut dyn FnMut(Vec<StreamEvent>),
        on_state: &'a mut dyn FnMut(SessionState),
    ) -> Self {
        Self {
            on_events,
            on_state,
            on_progress: None,
            on_warning: None,
            on_log: None,
            sources: None,
            on_turn: None,
        }
    }

    fn warning(&mut self, message: &str) {
        if let Some(observer) = self.on_warning.as_mut() {
            observer(message);
        }
    }

    fn log(&mut self, level: SessionLogLevel, message: &str) {
        if let Some(observer) = self.on_log.as_mut() {
            observer(level, message);
        }
    }
}

type StartupFactory<T> = dyn for<'a> Fn(Option<&'a StartupObserver<'a>>) -> Result<T> + Send + Sync;

/// Run one recognition consumer at a time. Control methods can be called from other threads.
pub struct SessionRunner {
    recognizer: Arc<dyn LiveRecognizer>,
    segmenter_factory: Box<StartupFactory<Box<dyn WindowSegmenter>>>,
    capture_factory: Box<StartupFactory<Arc<dyn Capture>>>,
    capture: Mutex<Option<Arc<dyn Capture>>>,
}

impl SessionRunner {
    pub fn new(
        recognizer: Arc<dyn LiveRecognizer>,
        segmenter_factory: impl Fn() -> Result<Box<dyn WindowSegmenter>> + Send + Sync + 'static,
        capture_factory: impl Fn() -> Result<Arc<dyn Capture>> + Send + Sync + 'static,
    ) -> Self {
        Self::new_with_startup_observer(
            recognizer,
            move |_| segmenter_factory(),
            move |_| capture_factory(),
        )
    }

    /// Pass the current run's startup observer to both preparation factories.
    pub fn new_with_startup_observer(
        recognizer: Arc<dyn LiveRecognizer>,
        segmenter_factory: impl for<'a> Fn(
            Option<&'a StartupObserver<'a>>,
        ) -> Result<Box<dyn WindowSegmenter>>
        + Send
        + Sync
        + 'static,
        capture_factory: impl for<'a> Fn(Option<&'a StartupObserver<'a>>) -> Result<Arc<dyn Capture>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            recognizer,
            segmenter_factory: Box::new(segmenter_factory),
            capture_factory: Box::new(capture_factory),
            capture: Mutex::new(None),
        }
    }

    pub fn request_stop(&self) {
        let capture = self.capture.lock().clone();
        if let Some(stoppable) = capture.as_deref().and_then(Capture::as_stoppable) {
            stoppable.request_stop();
        }
    }

    pub fn set_source(&self, source: &str) -> Result<SourceChange> {
        let capture = self.capture.lock().clone().ok_or_else(no_capture)?;
        let switchable = capture
            .as_switchable()
            .ok_or_else(|| AsrError::new("capture_unavailable", "当前采集器不支持切换音源"))?;
        switchable.set_source(source)
    }

    pub fn run(
        &self,
        language: &str,
        stop: &StopSignal,
        cancel: &dyn Cancellation,
        callbacks: SessionCallbacks<'_>,
    ) -> Result<()> {
        self.run_with_context(language, "", stop, cancel, callbacks)
    }

    pub fn run_with_context(
        &self,
        language: &str,
        context: &str,
        stop: &StopSignal,
        cancel: &dyn Cancellation,
        mut callbacks: SessionCallbacks<'_>,
    ) -> Result<()> {
        let timer = StartupTimer::new(callbacks.on_progress);
        thread::scope(|scope| {
            let mut capture = None;
            let mut segmenter = None;
            let mut stream = crate::routed::Streams::default();
            let mut capture_stopped = false;
            let (control_done, control_wait) = bounded::<()>(0);
            let mut control = None;
            let (mut cursor, mut duration, mut skipped_total) = (0.0_f64, 0.0_f64, 0.0_f64);
            let mut spooled = false;
            let mut reported: Vec<String> = Vec::new();
            let mut starts = [0_u64; 2];
            let mut report_warnings =
                |device: &dyn Capture, callbacks: &mut SessionCallbacks<'_>| {
                    for (i, input) in device.continuity().iter().enumerate() {
                        for count in starts[i]..input.starts {
                            callbacks.log(
                                SessionLogLevel::Info,
                                &format!(
                                    "capture start discontinuity input={} count={}",
                                    ["microphone", "system"][i],
                                    count + 1
                                ),
                            );
                        }
                        starts[i] = input.starts;
                    }
                    // Polls are snapshots, not a stream. Suppress a replay of the
                    // same occurrence only. Preserve identical new occurrences.
                    let warnings = device.warnings();
                    for warning in &warnings {
                        if let Some(i) = reported.iter().position(|old| old == warning) {
                            reported.swap_remove(i);
                        } else {
                            callbacks.log(SessionLogLevel::Warning, warning);
                            callbacks.warning(warning);
                        }
                    }
                    reported = warnings;
                };

            let result = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
                (callbacks.on_state)(SessionState::Preparing);
                segmenter = Some(timer.phase("segmentation_prepare", || {
                    (self.segmenter_factory)(callbacks.on_progress)
                })?);
                if stop.is_set() || cancel.is_set() {
                    return Ok(());
                }
                self.recognizer.prepare(callbacks.on_progress)?;
                if stop.is_set() || cancel.is_set() {
                    return Ok(());
                }
                timer.phase("stream_setup", || -> Result<()> {
                    capture = Some((self.capture_factory)(callbacks.on_progress)?);
                    let split =
                        capture.as_ref().unwrap().has_tracks() && callbacks.sources.is_some();
                    if split {
                        callbacks.sources.as_ref().unwrap().mark_split()
                    }
                    for lane in 0..if split { 2 } else { 1 } {
                        let detector = match segmenter.take() {
                            Some(s) => s,
                            None => (self.segmenter_factory)(callbacks.on_progress)?,
                        };
                        let detector = if split {
                            stream.route(detector, lane)
                        } else {
                            detector
                        };
                        let mut next = self.recognizer.create_stream_with_context(
                            Some(language),
                            context,
                            detector,
                        )?;
                        if let Some(turn) = callbacks.on_turn.clone() {
                            next.observe_turns(turn)
                        } else if split {
                            next.observe_turns(Arc::new(|_, _, _| {}))
                        }
                        stream.push(next);
                    }
                    Ok(())
                })?;
                if stop.is_set() || cancel.is_set() {
                    capture = None;
                    return Ok(());
                }
                let device = capture.as_ref().unwrap();
                if let Some(timeline) = callbacks.sources.take() {
                    device.observe_sources(timeline);
                }

                *self.capture.lock() = Some(device.clone());

                control = Some(
                    thread::Builder::new()
                        .name("capture-control".into())
                        .spawn_scoped(scope, move || {
                            catch_unwind(AssertUnwindSafe(|| {
                                while control_wait.try_recv() == Err(TryRecvError::Empty) {
                                    if stop.is_set() || cancel.is_set() {
                                        self.request_stop();
                                        return;
                                    }
                                    if control_wait.recv_timeout(CONTROL_INTERVAL)
                                        != Err(RecvTimeoutError::Timeout)
                                    {
                                        return;
                                    }
                                }
                            }))
                        })
                        .map_err(|error| AsrError::new("capture_unavailable", error.to_string()))?,
                );

                timer.phase("audio_start", || device.start())?;
                if !stop.is_set() && !cancel.is_set() {
                    (callbacks.on_state)(SessionState::Recording);
                }
                let (mut lag_clock, mut lag_cursor) = (Instant::now(), 0.0);
                loop {
                    device.heartbeat();
                    if cancel.is_set() {
                        return Ok(());
                    }
                    if stop.is_set() && !capture_stopped {
                        *self.capture.lock() = None;
                        (callbacks.on_state)(SessionState::Draining);
                        // A timed-out device still owns its inputs. Never retry stop in cleanup.
                        capture_stopped = true;
                        device.stop()?;
                    }
                    let status = device.status();
                    report_warnings(device.as_ref(), &mut callbacks);
                    duration = status.duration_seconds;
                    if status.state == CaptureState::Error {
                        return Err(AsrError::new(
                            "capture_failed",
                            "音频采集失败，请检查所选设备。",
                        ));
                    }
                    let finished = status.state == CaptureState::Stopped;
                    let available = if finished {
                        duration.max(0.0)
                    } else {
                        ((duration - 0.15).max(0.0) * 10.0).trunc() / 10.0
                    };
                    if lag_clock.elapsed() >= LAG_LOG_INTERVAL {
                        let speed = (cursor - lag_cursor) / lag_clock.elapsed().as_secs_f64();
                        callbacks.log(
                            SessionLogLevel::Info,
                            &format!(
                                "recognition lag={:.1}s speed={speed:.2}x",
                                duration - cursor
                            ),
                        );
                        lag_clock = Instant::now();
                        lag_cursor = cursor;
                    }
                    if available > cursor + 1e-5 {
                        let mut end = available.min(cursor + 1.0);
                        // Keep a short, still-readable disk prefix if a cache write
                        // failed part way through this window.
                        if status
                            .buffer_seconds
                            .is_some_and(|buffer| cursor < duration - buffer + 0.1)
                        {
                            let cached = device.backlog_end();
                            if cached > cursor + 1e-5 {
                                end = end.min(cached);
                            }
                        }
                        let audio = match stream.read(device.as_ref(), cursor, end) {
                            Ok(audio) => audio,
                            Err(error) => {
                                let Some(buffer) = status
                                    .buffer_seconds
                                    .filter(|_| error.code == "capture_backlog")
                                else {
                                    return Err(error);
                                };
                                // Re-read the boundary after window(): the device may
                                // have advanced. Never skip an extra safety margin.
                                let earliest = device.status().duration_seconds - buffer + 0.1;
                                let rate = f64::from(SAMPLE_RATE);
                                let first_frame =
                                    round_half_even_i64(earliest * rate) as f64 / rate;
                                let resume = if first_frame > cursor + 1e-5 {
                                    first_frame
                                } else {
                                    end
                                }
                                .min(available);
                                let skipped = resume - cursor;
                                callbacks.log(SessionLogLevel::Warning, &format!(
                                    "recognition fell behind the capture buffer at={cursor:.1}s skipped={skipped:.1}s"
                                ));
                                callbacks.warning(&format!(
                                    "无法补读 {cursor:.2}–{resume:.2} 秒的音频，已用静音补齐时间轴，这段内容未转写。"
                                ));
                                let mut position = cursor;
                                while position < resume - 1e-9 {
                                    if cancel.is_set() {
                                        return Ok(());
                                    }
                                    let step = (resume - position).min(1.0);
                                    let length =
                                        round_half_even_i64(step * f64::from(SAMPLE_RATE)) as usize;
                                    let silence = vec![0.; length];
                                    let events = stream.feed([&silence, &silence], false)?;
                                    if !events.is_empty() {
                                        (callbacks.on_events)(events);
                                    }
                                    position += step;
                                }
                                cursor = resume;
                                device.consumed_through(cursor);
                                skipped_total += skipped;
                                continue;
                            }
                        };
                        if !spooled
                            && status
                                .buffer_seconds
                                .is_some_and(|buffer| cursor < duration - buffer)
                        {
                            spooled = true;
                            callbacks.log(SessionLogLevel::Warning, &format!(
                                "recognition fell behind the memory buffer at={cursor:.1}s lag={:.1}s; reading the disk backlog",
                                duration - cursor
                            ));
                            callbacks.warning(SPOOL_WARNING);
                        }
                        let events =
                            stream.feed([&audio[0], &audio[1]], available - cursor < 2.0)?;
                        if !events.is_empty() {
                            (callbacks.on_events)(events);
                        }
                        cursor = end;
                        device.consumed_through(cursor);
                        continue;
                    }
                    if finished {
                        if !cancel.is_set() {
                            (callbacks.on_events)(stream.finish()?);
                            if let Some(error) = device.interruption() {
                                return Err(error);
                            }
                        }
                        return Ok(());
                    }
                    stop.wait(SESSION_INTERVAL);
                }
            }));

            let final_log = catch_unwind(AssertUnwindSafe(|| {
                if capture.is_some() {
                    callbacks.log(SessionLogLevel::Info, &format!(
                        "capture ended audio={duration:.1}s recognized={cursor:.1}s lag={:.1}s skipped={skipped_total:.1}s",
                        duration - cursor
                    ));
                }
            }));
            drop(control_done);
            let control_end =
                control.map_or(Ok(()), |thread| thread.join().and_then(|result| result));
            *self.capture.lock() = None;
            let stopped = catch_unwind(AssertUnwindSafe(|| {
                if let Some(capture) = capture.as_ref().filter(|_| !capture_stopped) {
                    let stopped = capture.stop();
                    report_warnings(capture.as_ref(), &mut callbacks);
                    stopped?;
                } else if let Some(capture) = &capture {
                    report_warnings(capture.as_ref(), &mut callbacks);
                }
                Ok(())
            }));
            let released = catch_unwind(AssertUnwindSafe(|| {
                stream.cancel()?;
                if let Some(segmenter) = &mut segmenter {
                    segmenter.close()?;
                }
                Ok(())
            }));
            let closed = catch_unwind(AssertUnwindSafe(|| {
                capture
                    .as_ref()
                    .and_then(|capture| capture.as_closable())
                    .map_or(Ok(()), |capture| capture.close())
            }));

            for outcome in [
                closed,
                released,
                stopped,
                final_log.and(control_end).map(|()| Ok(())),
                result,
            ] {
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return Err(error),
                    Err(panic) => resume_unwind(panic),
                }
            }
            Ok(())
        })
    }
}
