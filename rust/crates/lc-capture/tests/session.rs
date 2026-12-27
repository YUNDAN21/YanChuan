#[path = "common/segmenter.rs"]
mod segmenter;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};
use lc_asr_core::{
    AsrError, AudioData, EventStream, LiveRecognizer, Result, Segment, Sentence, StartupObserver,
    StartupState, StartupTimer, StreamEvent, StreamEventKind, WindowSegmenter,
};
use lc_capture::{
    Capture, CaptureState, CaptureStatus, ClosableCapture, SessionCallbacks, SessionRunner,
    SessionState, SourceChange, StopSignal, StoppableCapture, SwitchableCapture,
};
use lc_pycompat::round_half_even_i64;
use parking_lot::Mutex;
use segmenter::FakeSegmenter;

const TIMEOUT: Duration = Duration::from_secs(3);
type Trace = Arc<Mutex<Vec<&'static str>>>;

struct CaptureDouble {
    split: bool,
    duration: f64,
    buffer: Option<f64>,
    read_spool: bool,
    cached_prefix: f64,
    interrupted: bool,
    start_error: bool,
    status_error: bool,
    control_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    stop_error: bool,
    window_error: Option<AsrError>,
    start_stop: Option<Arc<StopSignal>>,
    finished: AtomicBool,
    switching: bool,
    source: Mutex<Option<String>>,
    windows: Mutex<Vec<(f64, f64)>>,
    trace: Trace,
}

impl CaptureDouble {
    fn new(duration: f64, finished: bool) -> Self {
        Self {
            duration,
            split: false,
            buffer: None,
            read_spool: false,
            cached_prefix: 0.0,
            interrupted: false,
            start_error: false,
            status_error: false,
            control_gate: Mutex::default(),
            stop_error: false,
            window_error: None,
            start_stop: None,
            finished: AtomicBool::new(finished),
            switching: false,
            source: Mutex::new(None),
            windows: Mutex::new(Vec::new()),
            trace: Arc::default(),
        }
    }

    fn pause_control_call(&self) {
        let gate = self.control_gate.lock().take();
        if let Some((entered, release)) = gate {
            entered.send(()).unwrap();
            release.recv_timeout(TIMEOUT).unwrap();
        }
    }
}

impl Capture for CaptureDouble {
    fn has_tracks(&self) -> bool {
        self.split
    }
    fn track_window(&self, a: f64, b: f64) -> Result<[Vec<f32>; 2]> {
        let n = round_half_even_i64((b - a) * 16000.) as usize;
        Ok([vec![0.5; n], vec![0.; n]])
    }
    fn start(&self) -> Result<()> {
        self.trace.lock().push("device.start");
        if let Some(stop) = &self.start_stop {
            stop.set();
        }
        if self.start_error {
            return Err(AsrError::new("capture_failed", "device failed"));
        }
        Ok(())
    }

    fn status(&self) -> CaptureStatus {
        let state = if self.status_error {
            CaptureState::Error
        } else if self.finished.load(Ordering::Acquire) {
            CaptureState::Stopped
        } else {
            CaptureState::Recording
        };
        let mut status = CaptureStatus::new(state, self.duration);
        status.buffer_seconds = self.buffer;
        status
    }

    fn heartbeat(&self) {}

    fn backlog_end(&self) -> f64 {
        self.cached_prefix
    }

    fn continuity(&self) -> [lc_capture::ContinuityStats; 2] {
        let mut stats = [lc_capture::ContinuityStats::default(); 2];
        if self.interrupted {
            stats[0].starts = 2;
            stats[1].starts = 1;
        }
        stats
    }

    fn warnings(&self) -> Vec<String> {
        if self.interrupted {
            vec![
                "音频不连续".into(),
                "音频不连续".into(),
                "录音已自动停止".into(),
            ]
        } else {
            vec![]
        }
    }

    fn interruption(&self) -> Option<AsrError> {
        (self.interrupted).then(|| AsrError::new("capture_failed", "录音已自动停止"))
    }

    fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        self.windows.lock().push((start, end));
        if let Some(error) = &self.window_error {
            return Err(error.clone());
        }
        if !self.read_spool
            && end > self.cached_prefix
            && self
                .buffer
                .is_some_and(|buffer| start < self.duration - buffer + 0.1)
        {
            return Err(AsrError::new("capture_backlog", "识别落后超出音频缓冲"));
        }
        let len = round_half_even_i64(end * 16000.0) - round_half_even_i64(start * 16000.0);
        AudioData::from_pcm16k(vec![0.1_f32; len as usize], None)
    }

    fn stop(&self) -> Result<()> {
        self.trace.lock().push("device.stop");
        if self.stop_error {
            return Err(AsrError::new("capture_unavailable", "音频设备结束超时。"));
        }
        self.finished.store(true, Ordering::Release);
        Ok(())
    }

    fn as_stoppable(&self) -> Option<&dyn StoppableCapture> {
        Some(self)
    }
    fn as_closable(&self) -> Option<&dyn ClosableCapture> {
        Some(self)
    }
    fn as_switchable(&self) -> Option<&dyn SwitchableCapture> {
        self.switching.then_some(self)
    }
}

impl StoppableCapture for CaptureDouble {
    fn request_stop(&self) {
        self.pause_control_call();
        self.trace.lock().push("device.request_stop");
        self.finished.store(true, Ordering::Release);
    }
}

impl SwitchableCapture for CaptureDouble {
    fn set_source(&self, source: &str) -> Result<SourceChange> {
        self.pause_control_call();
        *self.source.lock() = Some(source.to_owned());
        Ok(SourceChange::completed(Ok(source.to_owned())))
    }
}

impl ClosableCapture for CaptureDouble {
    fn close(&self) -> Result<()> {
        self.trace.lock().push("device.close");
        Ok(())
    }
}

struct RecognizerDouble {
    trace: Trace,
    prepare_cancel: Option<Arc<StopSignal>>,
    gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    counts: Arc<Mutex<(usize, usize)>>,
    creates: AtomicUsize,
}

impl RecognizerDouble {
    fn new(capture: &CaptureDouble) -> Self {
        Self {
            trace: capture.trace.clone(),
            prepare_cancel: None,
            gate: Mutex::new(None),
            counts: Arc::default(),
            creates: AtomicUsize::new(0),
        }
    }

    fn gate(&self) -> (Receiver<()>, Sender<()>) {
        let (entered, wait) = bounded(1);
        let (release, blocked) = bounded(1);
        *self.gate.lock() = Some((entered, blocked));
        (wait, release)
    }
}

impl LiveRecognizer for RecognizerDouble {
    fn prepare(&self, _: Option<&StartupObserver<'_>>) -> Result<()> {
        if let Some(cancel) = &self.prepare_cancel {
            cancel.set();
        }
        Ok(())
    }

    fn create_stream(
        &self,
        _: Option<&str>,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>> {
        self.creates.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(StreamDouble {
            segmenter,
            closed: false,
            trace: self.trace.clone(),
            gate: self.gate.lock().take(),
            counts: self.counts.clone(),
        }))
    }
}

struct StreamDouble {
    segmenter: Box<dyn WindowSegmenter>,
    closed: bool,
    trace: Trace,
    gate: Option<(Sender<()>, Receiver<()>)>,
    counts: Arc<Mutex<(usize, usize)>>,
}

impl EventStream for StreamDouble {
    fn feed(&mut self, samples: &[f32], emit_partial: bool) -> Result<Vec<StreamEvent>> {
        if let Some((entered, blocked)) = self.gate.take() {
            entered.send(()).unwrap();
            blocked.recv_timeout(TIMEOUT).unwrap();
        }
        let mut counts = self.counts.lock();
        counts.0 += samples.len();
        let silent = samples.iter().all(|sample| *sample == 0.0);
        if silent {
            counts.1 += samples.len();
        }
        Ok(if emit_partial && !silent {
            vec![StreamEvent {
                kind: StreamEventKind::Partial,
                segment: Some(Segment::new(
                    0,
                    0.0,
                    counts.0 as f64 / 16000.0,
                    "完整句子。",
                )),
                sentence: None,
            }]
        } else {
            Vec::new()
        })
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        self.trace.lock().push("stream.finish");
        self.closed = true;
        self.segmenter.close()?;
        let end = self.counts.lock().0 as f64 / 16000.0;
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Sentence,
            segment: None,
            sentence: Some(Sentence {
                id: 0,
                start_seconds: 0.0,
                end_seconds: end,
                text: "完整句子。".into(),
                segment_ids: vec![0],
                boundary: "end".into(),
            }),
        }])
    }

    fn cancel(&mut self) -> Result<()> {
        self.trace.lock().push("stream.cancel");
        self.closed = true;
        self.segmenter.close()
    }

    fn closed(&self) -> bool {
        self.closed
    }
}

fn runner(capture: &Arc<CaptureDouble>, recognizer: &Arc<RecognizerDouble>) -> SessionRunner {
    let capture = capture.clone();
    SessionRunner::new(
        recognizer.clone(),
        || Ok(Box::new(FakeSegmenter::default())),
        move || Ok(capture.clone()),
    )
}

fn silent_run(runner: &SessionRunner, stop: &StopSignal, cancel: &StopSignal) -> Result<()> {
    runner.run(
        "auto",
        stop,
        cancel,
        SessionCallbacks::new(&mut |_| {}, &mut |_| {}),
    )
}

#[test]
fn test_runner_preserves_short_tail_and_finalizes_semantics() {
    let duration = 27424.0 / 16000.0;
    let capture = Arc::new(CaptureDouble::new(duration, true));
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let runner = runner(&capture, &recognizer);
    let (mut states, mut events) = (Vec::new(), Vec::new());
    runner
        .run(
            "zh",
            &StopSignal::default(),
            &StopSignal::default(),
            SessionCallbacks::new(&mut |batch| events.extend(batch), &mut |state| {
                states.push(state)
            }),
        )
        .unwrap();
    assert_eq!(*capture.windows.lock(), [(0.0, 1.0), (1.0, duration)]);
    assert_eq!(states, [SessionState::Preparing, SessionState::Recording]);
    assert!(
        events
            .iter()
            .any(|event| event.kind == StreamEventKind::Sentence)
    );
    assert_eq!(
        *capture.trace.lock(),
        [
            "device.start",
            "stream.finish",
            "device.stop",
            "device.close"
        ]
    );
}

#[test]
fn test_cancel_during_prepare_never_opens_capture_and_closes_segmenter() {
    let cancel = Arc::new(StopSignal::default());
    let capture = Arc::new(CaptureDouble::new(1.0, false));
    let mut recognizer = RecognizerDouble::new(&capture);
    recognizer.prepare_cancel = Some(cancel.clone());
    let closed = Arc::new(AtomicBool::new(false));
    let state = closed.clone();
    let runner = SessionRunner::new(
        Arc::new(recognizer),
        move || {
            Ok(Box::new(FakeSegmenter {
                closed: state.clone(),
            }))
        },
        || panic!("capture factory called after cancel"),
    );
    silent_run(&runner, &StopSignal::default(), &cancel).unwrap();
    assert!(capture.trace.lock().is_empty());
    assert!(closed.load(Ordering::Acquire));
}

#[test]
fn test_capture_start_failure_releases_stream_and_device() {
    let mut capture = CaptureDouble::new(1.0, false);
    capture.start_error = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let trace = Mutex::new(Vec::new());
    let observer = |event| trace.lock().push(event);
    let mut ignore_events = |_| {};
    let mut ignore_state = |_| {};
    let mut callbacks = SessionCallbacks::new(&mut ignore_events, &mut ignore_state);
    callbacks.on_progress = Some(&observer);
    let error = runner(&capture, &recognizer)
        .run(
            "auto",
            &StopSignal::default(),
            &StopSignal::default(),
            callbacks,
        )
        .unwrap_err();
    assert_eq!(error.message, "device failed");
    assert_eq!(
        *capture.trace.lock(),
        [
            "device.start",
            "device.stop",
            "stream.cancel",
            "device.close"
        ]
    );
    let trace = trace.lock();
    let phases: Vec<_> = trace
        .iter()
        .map(|event| (event.stage.as_str(), event.state))
        .collect();
    assert_eq!(
        phases,
        [
            ("segmentation_prepare", StartupState::Started),
            ("segmentation_prepare", StartupState::Completed),
            ("stream_setup", StartupState::Started),
            ("stream_setup", StartupState::Completed),
            ("audio_start", StartupState::Started),
            ("audio_start", StartupState::Failed),
        ]
    );
}

#[test]
fn test_stop_drains_remaining_pcm_and_confirms_the_tail_once() {
    let duration = 24224.0 / 16000.0;
    let capture = Arc::new(CaptureDouble::new(duration, false));
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let (mut states, mut events) = (Vec::new(), Vec::new());
    let stop = StopSignal::default();
    runner(&capture, &recognizer)
        .run(
            "zh",
            &stop,
            &StopSignal::default(),
            SessionCallbacks::new(&mut |batch| events.extend(batch), &mut |state| {
                states.push(state);
                if state == SessionState::Recording {
                    stop.set();
                }
            }),
        )
        .unwrap();
    assert_eq!(
        states,
        [
            SessionState::Preparing,
            SessionState::Recording,
            SessionState::Draining
        ]
    );
    assert_eq!(capture.windows.lock().last().unwrap().1, duration);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == StreamEventKind::Sentence)
            .count(),
        1
    );
    assert_eq!(
        capture
            .trace
            .lock()
            .iter()
            .filter(|call| **call == "device.stop")
            .count(),
        1
    );
}

#[test]
fn test_cancel_stops_capture_and_does_not_request_final_inference() {
    let capture = Arc::new(CaptureDouble::new(1.3, false));
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let cancel = StopSignal::default();
    let mut events = Vec::new();
    runner(&capture, &recognizer)
        .run(
            "auto",
            &StopSignal::default(),
            &cancel,
            SessionCallbacks::new(
                &mut |batch| {
                    events.extend(batch);
                    cancel.set();
                },
                &mut |_| {},
            ),
        )
        .unwrap();
    assert!(
        !events.is_empty()
            && events
                .iter()
                .all(|event| event.kind == StreamEventKind::Partial)
    );
    let trace = capture.trace.lock();
    assert!(trace.ends_with(&["device.stop", "stream.cancel", "device.close"]));
}

#[test]
fn test_source_switch_forwards_to_capture_without_new_recognition_stream() {
    let duration = 24224.0 / 16000.0;
    let mut capture = CaptureDouble::new(duration, true);
    capture.switching = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let runner = runner(&capture, &recognizer);
    let mut events = Vec::new();
    assert_eq!(
        runner.set_source("system").unwrap_err().message,
        "当前没有正在采集的音频"
    );
    runner
        .run(
            "zh",
            &StopSignal::default(),
            &StopSignal::default(),
            SessionCallbacks::new(&mut |batch| events.extend(batch), &mut |state| {
                if state == SessionState::Recording {
                    assert_eq!(
                        runner.set_source("system").unwrap().wait().unwrap(),
                        "system"
                    );
                    assert_eq!(runner.set_source("both").unwrap().wait().unwrap(), "both");
                }
            }),
        )
        .unwrap();
    assert_eq!(capture.source.lock().as_deref(), Some("both"));
    assert_eq!(*capture.windows.lock(), [(0.0, 1.0), (1.0, duration)]);
    assert_eq!(recognizer.creates.load(Ordering::Relaxed), 1);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == StreamEventKind::Sentence)
            .count(),
        1
    );
    assert!(runner.set_source("microphone").is_err());
}

#[test]
fn test_source_switch_remains_available_while_inference_is_busy() {
    let mut capture = CaptureDouble::new(24224.0 / 16000.0, true);
    capture.switching = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let (entered, release) = recognizer.gate();
    let runner = runner(&capture, &recognizer);
    thread::scope(|scope| {
        let run =
            scope.spawn(|| silent_run(&runner, &StopSignal::default(), &StopSignal::default()));
        entered.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(
            runner
                .set_source("microphone")
                .unwrap()
                .wait_timeout(TIMEOUT)
                .unwrap()
                .unwrap(),
            "microphone"
        );
        assert!(!run.is_finished());
        release.send(()).unwrap();
        run.join().unwrap().unwrap();
    });
    assert_eq!(capture.source.lock().as_deref(), Some("microphone"));
}

#[test]
fn test_stop_signals_device_while_inference_is_blocked() {
    let capture = Arc::new(CaptureDouble::new(1.0, false));
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let (entered, release) = recognizer.gate();
    let runner = runner(&capture, &recognizer);
    let stop = StopSignal::default();
    thread::scope(|scope| {
        let run = scope.spawn(|| silent_run(&runner, &stop, &StopSignal::default()));
        entered.recv_timeout(TIMEOUT).unwrap();
        stop.set();
        let now = std::time::Instant::now();
        while !capture.finished.load(Ordering::Acquire) {
            assert!(now.elapsed() < Duration::from_secs(1));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(capture.trace.lock().contains(&"device.request_stop"));
        assert!(!run.is_finished());
        release.send(()).unwrap();
        run.join().unwrap().unwrap();
    });
}

#[test]
fn test_timed_out_stop_is_not_retried_during_cleanup() {
    let stop = Arc::new(StopSignal::default());
    let mut capture = CaptureDouble::new(0.0, false);
    capture.start_stop = Some(stop.clone());
    capture.stop_error = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let error = silent_run(
        &runner(&capture, &recognizer),
        &stop,
        &StopSignal::default(),
    )
    .unwrap_err();
    assert_eq!(error.message, "音频设备结束超时。");
    let trace = capture.trace.lock();
    assert_eq!(
        trace.iter().filter(|call| **call == "device.stop").count(),
        1
    );
    assert!(trace.ends_with(&["device.stop", "stream.cancel", "device.close"]));
}

fn backlog_run(read_spool: bool, prefix: f64) -> ((usize, usize), Vec<String>, Vec<String>) {
    let stop = Arc::new(StopSignal::default());
    let mut capture = CaptureDouble::new(200.0, false);
    capture.buffer = Some(90.0);
    capture.read_spool = read_spool;
    capture.cached_prefix = prefix;
    capture.start_stop = Some(stop.clone());
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let (mut warnings, mut logs) = (Vec::new(), Vec::new());
    let mut warning = |message: &str| warnings.push(message.to_owned());
    let mut log = |_, message: &str| logs.push(message.to_owned());
    let mut ignore_events = |_| {};
    let mut ignore_state = |_| {};
    let mut callbacks = SessionCallbacks::new(&mut ignore_events, &mut ignore_state);
    callbacks.on_warning = Some(&mut warning);
    callbacks.on_log = Some(&mut log);
    runner(&capture, &recognizer)
        .run("auto", &stop, &StopSignal::default(), callbacks)
        .unwrap();
    let counts = *recognizer.counts.lock();
    let trace = capture.trace.lock();
    assert_eq!(
        trace.iter().filter(|call| **call == "device.close").count(),
        1
    );
    assert!(trace.contains(&"stream.finish"));
    (counts, warnings, logs)
}

#[test]
fn test_backlog_skips_lost_audio_and_keeps_the_timeline() {
    let (counts, warnings, logs) = backlog_run(false, 0.0);
    assert_eq!(counts, (200 * 16000, 1761600));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("110.10"));
    assert!(
        logs.iter()
            .any(|log| log.contains("fell behind the capture buffer at=0.0s skipped=110.1s"))
    );
    assert!(logs.iter().any(|log| {
        log.contains("capture ended audio=200.0s recognized=200.0s lag=0.0s skipped=110.1s")
    }));
}

#[test]
fn test_backlog_read_from_disk_is_announced_once_and_loses_nothing() {
    let (counts, warnings, logs) = backlog_run(true, 0.0);
    assert_eq!(counts, (200 * 16000, 0));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("暂存"));
    assert!(
        logs.iter()
            .any(|log| log.contains("reading the disk backlog"))
    );
    assert!(logs.iter().any(|log| log.contains("skipped=0.0s")));
}

#[test]
fn partial_cache_failure_keeps_the_last_half_second_and_only_fills_the_hole() {
    let (counts, warnings, _) = backlog_run(false, 0.5);
    assert_eq!(counts, (200 * 16000, 1761600 - 8000));
    assert_eq!(warnings.len(), 2);
    assert!(warnings[1].contains("0.50–110.10"));
}

#[test]
fn test_other_capture_errors_still_end_the_session() {
    let stop = Arc::new(StopSignal::default());
    let mut capture = CaptureDouble::new(200.0, false);
    capture.window_error = Some(AsrError::new("capture_failed", "设备错误"));
    capture.start_stop = Some(stop.clone());
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let error = silent_run(
        &runner(&capture, &recognizer),
        &stop,
        &StopSignal::default(),
    )
    .unwrap_err();
    assert_eq!(error.message, "设备错误");
    assert!(
        capture
            .trace
            .lock()
            .ends_with(&["device.stop", "stream.cancel", "device.close"])
    );
}

#[test]
fn blocked_capture_control_does_not_hold_the_session_lock() {
    for switch_source in [true, false] {
        let mut capture = CaptureDouble::new(0.0, true);
        capture.switching = true;
        let (control_entered, control_wait) = bounded(1);
        let (control_release, control_resume) = bounded(1);
        *capture.control_gate.get_mut() = Some((control_entered, control_resume));
        let capture = Arc::new(capture);
        let recognizer = Arc::new(RecognizerDouble::new(&capture));
        let runner = runner(&capture, &recognizer);
        let (recording, recording_wait) = bounded(1);
        let (finish, finish_wait) = bounded(1);
        let (run_done, run_wait) = bounded(1);
        thread::scope(|scope| {
            let runner = &runner;
            scope.spawn(move || {
                let result = runner.run(
                    "auto",
                    &StopSignal::default(),
                    &StopSignal::default(),
                    SessionCallbacks::new(&mut |_| {}, &mut |state| {
                        if state == SessionState::Recording {
                            recording.send(()).unwrap();
                            finish_wait.recv_timeout(TIMEOUT).unwrap();
                        }
                    }),
                );
                run_done.send(result).unwrap();
            });
            recording_wait.recv_timeout(TIMEOUT).unwrap();
            scope.spawn(move || {
                if switch_source {
                    assert_eq!(
                        runner.set_source("system").unwrap().wait().unwrap(),
                        "system"
                    );
                } else {
                    runner.request_stop();
                }
            });
            control_wait.recv_timeout(TIMEOUT).unwrap();
            finish.send(()).unwrap();
            let done = run_wait.recv_timeout(Duration::from_secs(1));
            control_release.send(()).unwrap();
            done.expect("session cleanup waited for the capture control call")
                .unwrap();
        });
        assert!(capture.trace.lock().contains(&"device.close"));
    }
}

#[test]
fn capture_error_status_cancels_the_stream_and_closes_the_capture() {
    let mut capture = CaptureDouble::new(1.0, false);
    capture.status_error = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let runner = runner(&capture, &recognizer);
    let error = silent_run(&runner, &StopSignal::default(), &StopSignal::default()).unwrap_err();
    assert_eq!(
        error,
        AsrError::new("capture_failed", "音频采集失败，请检查所选设备。")
    );
    assert!(capture.windows.lock().is_empty());
    assert_eq!(
        *capture.trace.lock(),
        [
            "device.start",
            "device.stop",
            "stream.cancel",
            "device.close"
        ]
    );
}

#[test]
fn active_capture_without_switching_reports_unsupported_source_change() {
    let capture = Arc::new(CaptureDouble::new(0.0, true));
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let runner = runner(&capture, &recognizer);
    runner
        .run(
            "auto",
            &StopSignal::default(),
            &StopSignal::default(),
            SessionCallbacks::new(&mut |_| {}, &mut |state| {
                if state == SessionState::Recording {
                    let error = runner.set_source("system").unwrap_err();
                    assert_eq!(
                        error,
                        AsrError::new("capture_unavailable", "当前采集器不支持切换音源")
                    );
                }
            }),
        )
        .unwrap();
}

#[test]
fn test_startup_observer_is_forwarded_to_both_factories_for_each_run() {
    let capture = Arc::new(CaptureDouble::new(0.0, true));
    let segmenter_closed = Arc::new(AtomicBool::new(false));
    let capture_factory = capture.clone();
    let runner = SessionRunner::new_with_startup_observer(
        Arc::new(RecognizerDouble::new(&capture)),
        move |observer| {
            StartupTimer::new(observer).emit("segmenter_factory", StartupState::Reused, 0.0);
            Ok(Box::new(FakeSegmenter {
                closed: segmenter_closed.clone(),
            }))
        },
        move |observer| {
            StartupTimer::new(observer).emit("capture_factory", StartupState::Reused, 0.0);
            Ok(capture_factory.clone())
        },
    );
    for _ in 0..2 {
        let trace = Mutex::new(Vec::new());
        let observer = |event| trace.lock().push(event);
        let mut events = |_| {};
        let mut state = |_| {};
        let mut callbacks = SessionCallbacks::new(&mut events, &mut state);
        callbacks.on_progress = Some(&observer);
        runner
            .run(
                "auto",
                &StopSignal::default(),
                &StopSignal::default(),
                callbacks,
            )
            .unwrap();

        let trace = trace.into_inner();
        for (stage, factory) in [
            ("segmentation_prepare", "segmenter_factory"),
            ("stream_setup", "capture_factory"),
        ] {
            let started = trace
                .iter()
                .position(|event| event.stage == stage && event.state == StartupState::Started)
                .unwrap();
            let observed = trace
                .iter()
                .position(|event| event.stage == factory)
                .unwrap();
            let completed = trace
                .iter()
                .position(|event| event.stage == stage && event.state == StartupState::Completed)
                .unwrap();
            assert!(
                started < observed && observed < completed,
                "{stage}: {trace:?}"
            );
        }
    }
}

#[test]
fn identical_occurrences_survive_poll_dedup_and_automatic_stop_drains_before_error() {
    let mut logs = Vec::new();
    let mut log = |level, message: &str| logs.push((level, message.to_owned()));
    let mut capture = CaptureDouble::new(121.25, true);
    capture.interrupted = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let mut warnings = Vec::new();
    let mut warn = |message: &str| warnings.push(message.to_owned());
    let mut events = |_| {};
    let mut state = |_| {};
    let mut callbacks = SessionCallbacks::new(&mut events, &mut state);
    callbacks.on_warning = Some(&mut warn);
    callbacks.on_log = Some(&mut log);
    let error = runner(&capture, &recognizer)
        .run(
            "auto",
            &StopSignal::default(),
            &StopSignal::default(),
            callbacks,
        )
        .unwrap_err();
    assert_eq!(error.code, "capture_failed");
    assert_eq!(warnings, ["音频不连续", "音频不连续", "录音已自动停止"]);
    let starts = logs
        .iter()
        .filter(|(level, msg)| {
            *level == lc_capture::SessionLogLevel::Info && msg.contains("start discontinuity")
        })
        .count();
    assert_eq!(starts, 3);
    assert_eq!(recognizer.counts.lock().0, 1940000);
    assert!(capture.trace.lock().contains(&"stream.finish"));
}

#[test]
fn cancelling_a_large_gap_stops_silence_after_one_window() {
    let mut capture = CaptureDouble::new(3600.0, true);
    capture.buffer = Some(90.0);
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let (entered, release) = recognizer.gate();
    let cancel = StopSignal::default();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            entered.recv_timeout(TIMEOUT).unwrap();
            cancel.set();
            release.send(()).unwrap();
        });
        runner(&capture, &recognizer)
            .run(
                "auto",
                &StopSignal::default(),
                &cancel,
                SessionCallbacks::new(&mut |_| {}, &mut |_| {}),
            )
            .unwrap();
    });
    assert_eq!(*recognizer.counts.lock(), (16000, 16000));
}

#[test]
fn dual_live_session_consumes_two_complete_tracks_on_one_clock() {
    let mut capture = CaptureDouble::new(1.25, true);
    capture.split = true;
    let capture = Arc::new(capture);
    let recognizer = Arc::new(RecognizerDouble::new(&capture));
    let run = runner(&capture, &recognizer);
    let sources = Arc::new(lc_capture::SourceTimeline::default());
    let mut events = vec![];
    let mut receive = |batch: Vec<StreamEvent>| events.extend(batch);
    let mut state = |_| {};
    let mut callbacks = SessionCallbacks::new(&mut receive, &mut state);
    callbacks.sources = Some(sources.clone());
    run.run(
        "zh",
        &StopSignal::default(),
        &StopSignal::default(),
        callbacks,
    )
    .unwrap();
    assert_eq!(recognizer.creates.load(Ordering::Relaxed), 2);
    assert_eq!(*recognizer.counts.lock(), (40000, 20000));
    assert!(capture.windows.lock().is_empty());
    assert_eq!(sources.route(4), Some(lc_capture::AudioSource::Microphone));
    assert_eq!(sources.route(5), Some(lc_capture::AudioSource::System));
    assert_eq!(
        events
            .iter()
            .filter_map(|e| e.sentence.as_ref().map(|s| s.id))
            .collect::<Vec<_>>(),
        [0, 1]
    );
}
