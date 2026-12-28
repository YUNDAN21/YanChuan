use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use lc_asr_core::{AsrError, AudioData, Result};
use lc_pycompat::round_half_even_i64;
use parking_lot::{Condvar, Mutex};

use crate::protocols::{SourceCompletion, no_capture};
use crate::{
    AudioHost, AudioInput, AudioSink, Backlog, CallbackControl, Capture, CaptureState,
    CaptureStatus, CapturedBlock, Clock, ClosableCapture, Device, DeviceKind, InputEvent,
    SourceChange, StoppableCapture, SwitchableCapture, TimedInputCallback, mix_samples,
    overlapping,
};

const DEVICE_TIMEOUT: Duration = Duration::from_secs(12);
const OWNER_INTERVAL: Duration = Duration::from_millis(50);
const INPUTS: [DeviceKind; 2] = [DeviceKind::Microphone, DeviceKind::System];
const INPUT_NAMES: [&str; 2] = ["麦克风", "系统声音"];
const TAIL_LOST: &str = "停流或切换音源时部分尾帧未能写入，末尾音频可能不完整。";
const CACHE_FAILED: &str = "临时音频缓存读写失败，超出内存缓冲的音频可能无法补读。";
const IDLE_STOP: &str = "识别长时间未响应，录音已自动停止，请核对末尾内容。";
const ENDING: &str = "录音正在结束";

static OWNED: Mutex<bool> = Mutex::new(false);

struct DeviceOwnership;

impl DeviceOwnership {
    fn reserve() -> Result<Self> {
        let mut owned = OWNED.lock();
        if *owned {
            return Err(AsrError::new(
                "capture_busy",
                "上一段录音的音频设备仍在释放，请稍后再试。",
            ));
        }
        *owned = true;
        Ok(Self)
    }
}

impl Drop for DeviceOwnership {
    fn drop(&mut self) {
        *OWNED.lock() = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Microphone,
    System,
    Both,
}

impl Source {
    fn parse(source: &str) -> Result<Self> {
        match source {
            "microphone" => Ok(Self::Microphone),
            "system" => Ok(Self::System),
            "both" => Ok(Self::Both),
            _ => Err(AsrError::new(
                "invalid_options",
                "音源必须为 system、microphone 或 both",
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Microphone => "microphone",
            Self::System => "system",
            Self::Both => "both",
        }
    }

    fn includes(self, kind: DeviceKind) -> bool {
        matches!(
            (self, kind),
            (Self::Both, _)
                | (Self::Microphone, DeviceKind::Microphone)
                | (Self::System, DeviceKind::System)
        )
    }
}

pub struct RecordingOptions {
    pub microphone_id: Option<String>,
    pub system_id: Option<String>,
    pub limit_seconds: Option<f64>,
    pub buffer_seconds: f64,
    pub archive: Option<Arc<dyn AudioSink>>,
    pub backlog: Option<Arc<dyn Backlog>>,
    pub idle_seconds: f64,
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            microphone_id: None,
            system_id: None,
            limit_seconds: None,
            buffer_seconds: 90.0,
            archive: None,
            backlog: None,
            idle_seconds: 120.0,
        }
    }
}

pub struct Recording {
    inner: Arc<RecordingInner>,
}

struct RecordingInner {
    host: Arc<dyn AudioHost>,
    clock: Arc<dyn Clock>,
    options: RecordingOptions,
    state: Mutex<State>,
    changed: Condvar,
    written: Mutex<f64>,
    sources: std::sync::OnceLock<Arc<crate::SourceTimeline>>,
}

struct State {
    source: Source,
    thread_started: bool,
    ready: bool,
    done: bool,
    stopping: bool,
    started: Option<f64>,
    stop_at: Option<f64>,
    duration: f64,
    heartbeat: f64,
    error: Option<Failure>,
    warnings: Vec<String>,
    continuity: [crate::ContinuityStats; 2],
    tracks: [VecDeque<Arc<CapturedBlock>>; 2],
    close_requested: bool,
    requests: VecDeque<(Source, SourceCompletion)>,
}

impl State {
    fn warn(&mut self, message: &str) {
        if !self.warnings.iter().any(|item| item == message) {
            self.warnings.push(message.to_owned());
        }
    }
}

enum Failure {
    Device(String),
    Domain(AsrError),
}

impl Failure {
    fn message(&self) -> &str {
        match self {
            Self::Device(message) => message,
            Self::Domain(error) => &error.message,
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Device(error.to_string())
    }
}

impl From<AsrError> for Failure {
    fn from(error: AsrError) -> Self {
        Self::Domain(error)
    }
}

enum Route {
    Pending(crate::ContinuityStats),
    Active(f64),
    Retired { since: f64, until: f64 },
    Failed(String),
}

impl Route {
    // A switching input may deliver packets from start() before it succeeds.
    // Keep those counts private until the owner accepts the new timeline.
    fn record(
        &mut self,
        counters: &mut crate::ContinuityStats,
        issue: crate::ContinuityEvent,
        rate: u32,
        tail: bool,
    ) {
        match self {
            Self::Pending(pending) => pending.record(issue, rate),
            Self::Active(_) => counters.record(issue, rate),
            Self::Retired { .. } if tail => counters.record(issue, rate),
            Self::Failed(_) | Self::Retired { .. } => {}
        }
    }

    fn activate(&mut self, counters: &mut crate::ContinuityStats, boundary: f64) {
        if let Self::Pending(pending) = self {
            counters.merge(*pending);
            *self = Self::Active(boundary);
        }
    }
}

struct Entry {
    kind: DeviceKind,
    input: Box<dyn AudioInput>,
    route: Arc<Mutex<Route>>,
    stopped: bool,
}

impl Entry {
    fn stop(&mut self) -> io::Result<()> {
        self.input.stop()?;
        self.stopped = true;
        Ok(())
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = catch_unwind(AssertUnwindSafe(|| self.input.stop()));
        }
        let _ = catch_unwind(AssertUnwindSafe(|| self.input.close()));
    }
}

pub fn list_devices(host: &dyn AudioHost) -> Result<Vec<Device>> {
    let enumerate = || {
        host.initialize()?;
        let devices = catch_unwind(AssertUnwindSafe(|| host.devices()));
        catch_unwind(AssertUnwindSafe(|| host.terminate()))
            .unwrap_or_else(|_| Err(io::Error::other("音频设备枚举清理异常。")))?;
        devices.unwrap_or_else(|_| Err(io::Error::other("音频设备枚举异常。")))
    };
    catch_unwind(AssertUnwindSafe(enumerate))
        .unwrap_or_else(|_| Err(io::Error::other("音频设备初始化异常。")))
        .map_err(|error| {
            AsrError::new(
                "capture_unavailable",
                format!("无法枚举 WASAPI 音频设备：{error}"),
            )
        })
}

impl Recording {
    pub fn new(
        host: Arc<dyn AudioHost>,
        clock: Arc<dyn Clock>,
        source: &str,
        options: RecordingOptions,
    ) -> Result<Self> {
        let source = Source::parse(source)?;
        let heartbeat = clock.now();
        Ok(Self {
            inner: Arc::new(RecordingInner {
                host,
                clock,
                options,
                state: Mutex::new(State {
                    source,
                    thread_started: false,
                    ready: false,
                    done: false,
                    stopping: false,
                    started: None,
                    stop_at: None,
                    duration: 0.0,
                    heartbeat,
                    error: None,
                    warnings: Vec::new(),
                    continuity: Default::default(),
                    tracks: Default::default(),
                    close_requested: false,
                    requests: VecDeque::new(),
                }),
                changed: Condvar::new(),
                written: Mutex::new(0.0),
                sources: Default::default(),
            }),
        })
    }

    pub fn start(&self) -> Result<()> {
        self.start_with(|run| {
            thread::Builder::new()
                .name("wasapi-capture".into())
                .spawn(run)
                .map(drop)
        })
    }

    fn start_with(
        &self,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>,
    ) -> Result<()> {
        let ownership = DeviceOwnership::reserve()?;
        {
            let mut state = self.inner.state.lock();
            if state.thread_started {
                return Err(AsrError::new(
                    "capture_unavailable",
                    "threads can only be started once",
                ));
            }
            state.thread_started = true;
        }
        let inner = self.inner.clone();
        if let Err(error) = spawn(Box::new(move || inner.run(ownership))) {
            self.inner.state.lock().thread_started = false;
            return Err(AsrError::new("capture_unavailable", error.to_string()));
        }
        let mut state = self.inner.state.lock();
        let starting = |state: &mut State| !state.ready || (state.error.is_some() && !state.done);
        self.inner
            .changed
            .wait_while_for(&mut state, starting, DEVICE_TIMEOUT);
        if starting(&mut state) {
            state.stopping = true;
            self.inner.changed.notify_all();
            return Err(AsrError::new(
                "capture_unavailable",
                "音频设备启动超时，请检查设备权限或占用状态。",
            ));
        }
        if let Some(error) = &state.error {
            return Err(AsrError::new(
                "capture_unavailable",
                format!("录音启动失败：{}", error.message()),
            ));
        }
        Ok(())
    }

    pub fn status(&self) -> CaptureStatus {
        let state = self.inner.state.lock();
        let status = if state.error.is_some() {
            CaptureState::Error
        } else if state.done {
            CaptureState::Stopped
        } else {
            CaptureState::Recording
        };
        CaptureStatus {
            state: status,
            source: Some(state.source.as_str().into()),
            duration_seconds: self.inner.duration(&state),
            limit_seconds: self.inner.options.limit_seconds,
            buffer_seconds: Some(self.inner.options.buffer_seconds),
            buffered_blocks: state.tracks.iter().map(VecDeque::len).sum(),
            saved_audio: self.inner.options.archive.is_some(),
        }
    }

    pub fn continuity(&self) -> [crate::ContinuityStats; 2] {
        self.inner.state.lock().continuity
    }

    pub fn warnings(&self) -> Vec<String> {
        let (mut warnings, stats) = {
            let state = self.inner.state.lock();
            (state.warnings.clone(), state.continuity)
        };
        for (input, name) in stats.iter().zip(INPUT_NAMES) {
            if input.anomalies != 0 {
                warnings.push(input.warning(name));
            }
        }
        if self
            .inner
            .options
            .backlog
            .as_ref()
            .is_some_and(|spool| spool.failed())
        {
            warnings.push(CACHE_FAILED.into());
        }
        warnings
    }

    pub fn request_stop(&self) {
        let mut state = self.inner.state.lock();
        state.stop_at.get_or_insert_with(|| self.inner.clock.now());
        state.stopping = true;
        self.inner.changed.notify_all();
    }

    pub fn stop(&self) -> Result<Option<Arc<dyn AudioSink>>> {
        self.request_stop();
        let mut state = self.inner.state.lock();
        if !state.thread_started {
            return Ok(self.inner.options.archive.clone());
        }
        self.inner
            .changed
            .wait_while_for(&mut state, |state| !state.done, DEVICE_TIMEOUT);
        if !state.done {
            return Err(AsrError::new("capture_unavailable", "音频设备结束超时。"));
        }
        match &state.error {
            Some(Failure::Domain(error)) => Err(error.clone()),
            Some(Failure::Device(error)) => Err(AsrError::new(
                "capture_failed",
                format!("录音失败：{error}"),
            )),
            None => Ok(self.inner.options.archive.clone()),
        }
    }

    pub fn close(&self) -> Result<()> {
        let mut state = self.inner.state.lock();
        if state.close_requested {
            return Ok(());
        }
        state.close_requested = true;
        if state.thread_started && !state.done {
            // The owner must still persist and finish the frozen tail after a timeout.
            return Ok(());
        }
        for track in &mut state.tracks {
            track.clear();
        }
        drop(state);
        self.inner
            .close_backlog()
            .map_err(|error| AsrError::new("storage_failed", error.to_string()))
    }

    pub fn set_source(&self, source: &str) -> Result<SourceChange> {
        let source = Source::parse(source)?;
        let mut state = self.inner.state.lock();
        if !state.ready || state.stopping || state.done {
            return Err(no_capture());
        }
        let (change, completion) = SourceChange::pending();
        state.requests.push_back((source, completion));
        self.inner.changed.notify_all();
        Ok(change)
    }

    pub fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        let state = self.inner.state.lock();
        let duration = self.inner.duration(&state);
        let earliest = (duration - self.inner.options.buffer_seconds + 0.1).max(0.0);
        if round_half_even_i64(start * 16000.0) < round_half_even_i64(earliest * 16000.0) {
            drop(state);
            if let Some(sink) = self.inner.sink()
                && end <= sink.duration() + 1e-9
            {
                let samples = sink.samples(start, end)?;
                if samples.len() as i64
                    == round_half_even_i64(end * 16000.0) - round_half_even_i64(start * 16000.0)
                {
                    return AudioData::from_pcm16k(samples, None);
                }
            }
            return Err(AsrError::new(
                "capture_backlog",
                "识别落后超出音频缓冲，这段音频已无法转写。",
            ));
        }
        let tracks = state
            .tracks
            .each_ref()
            .map(|track| overlapping(track.iter().cloned(), start, end));
        drop(state);
        AudioData::from_pcm16k(self.inner.mix_tracks(tracks, start, end), None)
    }

    pub fn heartbeat(&self) {
        self.inner.state.lock().heartbeat = self.inner.clock.now();
    }

    pub fn flush_to(&self, end: f64) -> Result<()> {
        if let Some(sink) = self.inner.sink() {
            self.inner.persist(sink, end)?;
        }
        Ok(())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let state = self.inner.state.lock();
        if state.thread_started && !state.done && !state.stopping {
            drop(state);
            self.request_stop();
        }
    }
}

impl Capture for Recording {
    fn has_tracks(&self) -> bool {
        true
    }
    fn track_window(&self, start: f64, end: f64) -> Result<[Vec<f32>; 2]> {
        let state = self.inner.state.lock();
        let earliest =
            (self.inner.duration(&state) - self.inner.options.buffer_seconds + 0.1).max(0.);
        if round_half_even_i64(start * 16000.) < round_half_even_i64(earliest * 16000.) {
            drop(state);
            if let Some(sink) = self.inner.sink()
                && end <= sink.duration() + 1e-9
            {
                let pair = sink.tracks(start, end)?;
                if pair.iter().all(|x| {
                    x.len() as i64
                        == round_half_even_i64(end * 16000.) - round_half_even_i64(start * 16000.)
                }) {
                    return Ok(pair);
                }
            }
            return Err(AsrError::new("capture_backlog", "无法补读两路音频。"));
        }
        let tracks = state
            .tracks
            .each_ref()
            .map(|track| overlapping(track.iter().cloned(), start, end));
        drop(state);
        Ok(self.inner.render_tracks(&tracks, start, end))
    }
    fn observe_sources(&self, timeline: Arc<crate::SourceTimeline>) {
        let _ = self.inner.sources.set(timeline);
    }
    fn continuity(&self) -> [crate::ContinuityStats; 2] {
        Recording::continuity(self)
    }

    fn warnings(&self) -> Vec<String> {
        Recording::warnings(self)
    }

    fn backlog_end(&self) -> f64 {
        self.inner.sink().map_or(0.0, AudioSink::duration)
    }

    fn consumed_through(&self, seconds: f64) {
        if let Some(spool) = &self.inner.options.backlog {
            spool.release_before((seconds - crate::BACKLOG_MARGIN_SECONDS).max(0.0));
        }
    }

    fn interruption(&self) -> Option<AsrError> {
        self.inner
            .state
            .lock()
            .warnings
            .iter()
            .any(|item| item == IDLE_STOP)
            .then(|| AsrError::new("capture_failed", IDLE_STOP))
    }

    fn start(&self) -> Result<()> {
        self.start()
    }
    fn status(&self) -> CaptureStatus {
        self.status()
    }
    fn heartbeat(&self) {
        self.heartbeat();
    }
    fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        self.window(start, end)
    }
    fn stop(&self) -> Result<()> {
        self.stop().map(drop)
    }
    fn as_switchable(&self) -> Option<&dyn SwitchableCapture> {
        Some(self)
    }
    fn as_stoppable(&self) -> Option<&dyn StoppableCapture> {
        Some(self)
    }
    fn as_closable(&self) -> Option<&dyn ClosableCapture> {
        Some(self)
    }
}

impl SwitchableCapture for Recording {
    fn set_source(&self, source: &str) -> Result<SourceChange> {
        self.set_source(source)
    }
}

impl StoppableCapture for Recording {
    fn request_stop(&self) {
        self.request_stop();
    }
}

impl ClosableCapture for Recording {
    fn close(&self) -> Result<()> {
        self.close()
    }
}

impl RecordingInner {
    fn sink(&self) -> Option<&dyn AudioSink> {
        self.options.archive.as_deref().or_else(|| {
            self.options
                .backlog
                .as_deref()
                .map(|backlog| backlog as &dyn AudioSink)
        })
    }

    fn duration(&self, state: &State) -> f64 {
        let duration = if state.done {
            state.duration
        } else {
            state.started.map_or(0.0, |started| {
                (state.stop_at.unwrap_or_else(|| self.clock.now()) - started).max(0.0)
            })
        };
        round_half_even_i64(duration * 16000.0) as f64 / 16000.0
    }

    fn open_input(self: &Arc<Self>, devices: &[Device], kind: DeviceKind) -> io::Result<Entry> {
        let (selected, label) = match kind {
            DeviceKind::Microphone => (self.options.microphone_id.as_deref(), "麦克风"),
            DeviceKind::System => (self.options.system_id.as_deref(), "系统声音"),
        };
        let device = devices
            .iter()
            .filter(|device| device.kind == kind && selected.is_none_or(|id| device.id == id))
            .min_by_key(|device| !device.default)
            .ok_or_else(|| {
                io::Error::other(format!("找不到所选的{label}设备，请检查设备连接和选择。"))
            })?;
        let rate = device.sample_rate;
        let channels = device.channels.min(2);
        let route = Arc::new(Mutex::new(Route::Pending(Default::default())));
        let weak = Arc::downgrade(self);
        let route_for_callback = route.clone();
        let callback: TimedInputCallback = Arc::new(move |event, time| {
            let Some(inner) = weak.upgrade() else {
                return CallbackControl::Stop;
            };
            catch_unwind(AssertUnwindSafe(|| {
                inner.callback(&route_for_callback, kind, rate, channels, event, time)
            }))
            .unwrap_or_else(|_| {
                inner.input_failed(&route_for_callback, "音频采集回调异常。".into());
                CallbackControl::Stop
            })
        });
        let input = self
            .host
            .open_timed_input(device, channels, self.clock.as_ref(), callback)?;
        Ok(Entry {
            kind,
            input,
            route,
            stopped: false,
        })
    }

    fn input_failed(&self, route: &Mutex<Route>, error: String) {
        let mut state = self.state.lock();
        if state.stopping {
            return;
        }
        let mut route = route.lock();
        match *route {
            Route::Pending(_) => *route = Route::Failed(error),
            Route::Active(_) => {
                state.error = Some(Failure::Device(error));
                state.stopping = true;
                self.changed.notify_all();
            }
            Route::Retired { .. } | Route::Failed(_) => {}
        }
    }

    fn callback(
        &self,
        route: &Mutex<Route>,
        kind: DeviceKind,
        rate: u32,
        channels: u16,
        event: InputEvent<'_>,
        time: Option<f64>,
    ) -> CallbackControl {
        let index = usize::from(kind == DeviceKind::System);
        if let InputEvent::Continuity(issue) = event {
            let mut state = self.state.lock();
            if !state.done {
                route
                    .lock()
                    .record(&mut state.continuity[index], issue, rate, false);
            }
            return CallbackControl::Continue;
        }
        let started = self.state.lock().started;
        let InputEvent::Pcm {
            interleaved,
            frames,
            channels: actual_channels,
            flags,
        } = event
        else {
            if let InputEvent::Error(error) = event {
                self.input_failed(route, error.to_string());
            }
            return CallbackControl::Stop;
        };
        if actual_channels != channels
            || channels == 0
            || rate == 0
            || frames.checked_mul(usize::from(channels)) != Some(interleaved.len())
        {
            self.input_failed(route, "音频设备返回了无效的 PCM 帧。".into());
            return CallbackControl::Stop;
        }
        let prepared = if frames != 0
            && let Some(started) = started
        {
            let offset = time.map_or_else(
                || (self.clock.now() - started - frames as f64 / f64::from(rate)).max(0.0),
                |time| time - started,
            );
            let samples: Vec<_> = interleaved
                .chunks_exact(usize::from(channels))
                .map(|frame| {
                    // NumPy sums each frame in float32 and divides by its integer channel count.
                    let sum: f32 = frame.iter().copied().fold(0.0, |sum, value| sum + value);
                    (f64::from(sum) / f64::from(channels)) as f32
                })
                .collect();
            Some((offset, samples))
        } else {
            None
        };
        let mut state = self.state.lock();
        let tail = flags & crate::INPUT_TAIL != 0;
        // Non-WASAPI adapters may still mark an overflow on a whole PCM block.
        if frames != 0 && flags & !crate::INPUT_TAIL != 0 && !state.done {
            route.lock().record(
                &mut state.continuity[index],
                crate::ContinuityEvent::Anomaly {
                    missing_frames: None,
                    timestamp_error: false,
                },
                rate,
                tail,
            );
        }
        if state.done {
            return CallbackControl::Stop;
        }
        if let Some((mut offset, samples)) = prepared {
            let (since, until) = match *route.lock() {
                Route::Active(since) => (
                    since,
                    state.stopping.then(|| {
                        let end = self.duration(&state);
                        self.options
                            .limit_seconds
                            .map_or(end, |limit| end.min(limit))
                    }),
                ),
                Route::Retired { since, until } => (since, Some(until)),
                _ => return CallbackControl::Continue,
            };
            // A legacy host can deliver several batches in one wake-up. Use
            // the previous frame boundary within one capture buffer's latency.
            if time.is_none() && frames == 1024 && flags == 0 {
                let next = state.tracks[index]
                    .back()
                    .map_or(since, |block| since.max(block.end_seconds()));
                if (offset - next).abs() <= 0.100 {
                    offset = next;
                }
            }
            if let Some(until) = until {
                // Halt callbacks run after the stop/switch request. Never extend
                // the session or overlap data already delivered by this input.
                if tail && time.is_none() {
                    offset = until - frames as f64 / f64::from(rate);
                }
                let remaining =
                    round_half_even_i64((until - offset) * f64::from(rate)).max(0) as usize;
                let keep = remaining.min(samples.len());
                let floor = state.tracks[index]
                    .back()
                    .map_or(since, |block| since.max(block.end_seconds()));
                let trim = round_half_even_i64((floor - offset) * f64::from(rate)).max(0) as usize;
                if tail && trim > 0 {
                    state.warn(TAIL_LOST);
                }
                if trim < keep {
                    let start = offset + trim as f64 / f64::from(rate);
                    let block = CapturedBlock::captured(
                        state.tracks[index].back().map(Arc::as_ref),
                        start,
                        rate,
                        samples[trim..keep].to_vec(),
                    );
                    state.tracks[index].push_back(Arc::new(block));
                }
                // Stop discards the remainder of the driver's packet. Allow
                // queued blocks and the final flush until we reach the cutoff.
                if !tail && remaining <= samples.len() {
                    return CallbackControl::Stop;
                }
            } else if self
                .options
                .limit_seconds
                .is_none_or(|limit| offset < limit)
            {
                // The callback and switch clocks can differ by a fraction of a
                // sample even at the same boundary. Match tail and mixer rounding.
                let trim = round_half_even_i64((since - offset) * f64::from(rate)).max(0) as usize;
                if trim < samples.len() {
                    let block_offset = (offset + trim as f64 / f64::from(rate)).max(since);
                    let block = CapturedBlock::captured(
                        state.tracks[index].back().map(Arc::as_ref),
                        block_offset,
                        rate,
                        samples[trim..].to_vec(),
                    );
                    state.tracks[index].push_back(Arc::new(block));
                    self.prune(&mut state, block_offset);
                }
            }
        }
        CallbackControl::Continue
    }

    fn switch(self: &Arc<Self>, streams: &mut Vec<Entry>, source: Source) -> io::Result<()> {
        let devices = self.host.devices()?;
        let mut added = Vec::new();
        for kind in INPUTS {
            if !source.includes(kind) || streams.iter().any(|entry| entry.kind == kind) {
                continue;
            }
            if self.state.lock().stopping {
                return Err(io::Error::other(ENDING));
            }
            added.push(self.open_input(&devices, kind)?);
            if self.state.lock().stopping {
                return Err(io::Error::other(ENDING));
            }
            added.last_mut().unwrap().input.start()?;
        }
        let mut state = self.state.lock();
        if state.stopping {
            return Err(io::Error::other(ENDING));
        }
        for entry in &added {
            if let Route::Failed(error) = &*entry.route.lock() {
                return Err(io::Error::other(error.clone()));
            }
        }
        let started = state.started.expect("inputs started before switching");
        let boundary = self.clock.now() - started;
        for entry in &added {
            let index = usize::from(entry.kind == DeviceKind::System);
            entry
                .route
                .lock()
                .activate(&mut state.continuity[index], boundary);
        }
        let mut removed = Vec::new();
        // Close the removed inputs only after publishing the new boundary and unlocking.
        for entry in std::mem::take(streams) {
            if source.includes(entry.kind) {
                streams.push(entry);
            } else {
                let mut route = entry.route.lock();
                if let Route::Active(since) = *route {
                    *route = Route::Retired {
                        since,
                        until: boundary,
                    };
                }
                drop(route);
                removed.push(entry);
            }
        }
        streams.extend(added);
        state.source = source;
        drop(state);
        for mut entry in removed {
            if entry.stop().is_err() {
                self.state.lock().warn(TAIL_LOST);
            }
        }
        Ok(())
    }

    fn change_sources(self: &Arc<Self>, streams: &mut Vec<Entry>) {
        loop {
            let (source, completion, previous) = {
                let mut state = self.state.lock();
                if state.stopping {
                    return;
                }
                let Some((source, completion)) = state.requests.pop_front() else {
                    return;
                };
                (source, completion, state.source)
            };
            if !completion.begin() {
                continue;
            }
            let changed = if source == previous {
                Ok(())
            } else {
                catch_unwind(AssertUnwindSafe(|| self.switch(streams, source)))
                    .unwrap_or_else(|_| Err(io::Error::other("音频设备切换异常。")))
            };
            completion.complete(changed.map(|()| source.as_str().into()).map_err(|error| {
                AsrError::new("capture_source_failed", format!("切换音源失败：{error}"))
            }));
        }
    }

    fn run(self: Arc<Self>, ownership: DeviceOwnership) {
        let mut streams = Vec::new();
        let mut initialized = false;
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.capture(&mut streams, &mut initialized)
        }))
        .unwrap_or_else(|_| Err(Failure::Device("音频采集线程异常。".into())));
        let pending = {
            let mut state = self.state.lock();
            state.stopping = true;
            if state.error.is_none() {
                state.error = result.err();
            }
            std::mem::take(&mut state.requests)
        };
        drop(pending);
        // Isolate destructors individually so a second backend panic cannot abort cleanup.
        for entry in streams {
            if catch_unwind(AssertUnwindSafe(|| drop(entry))).is_err() {
                self.state
                    .lock()
                    .error
                    .get_or_insert_with(|| Failure::Device("音频设备清理异常。".into()));
            }
        }
        if initialized {
            let _ = catch_unwind(AssertUnwindSafe(|| self.host.terminate()));
        }
        if let Some(sink) = self.sink() {
            let finish = catch_unwind(AssertUnwindSafe(|| sink.finish()))
                .unwrap_or_else(|_| Err(io::Error::other("录音归档结束异常。")));
            if let Err(error) = finish {
                self.state.lock().error.get_or_insert_with(|| error.into());
            }
        }
        let mut state = self.state.lock();
        if state.close_requested {
            drop(state);
            let result = catch_unwind(AssertUnwindSafe(|| self.close_backlog()))
                .unwrap_or_else(|_| Err(io::Error::other("录音缓存关闭异常。")));
            state = self.state.lock();
            if let Err(error) = result {
                state.error.get_or_insert_with(|| error.into());
            }
            for track in &mut state.tracks {
                track.clear();
            }
        }
        state.ready = true;
        state.done = true;
        drop(ownership);
        self.changed.notify_all();
    }

    fn close_backlog(&self) -> io::Result<()> {
        self.options
            .backlog
            .as_ref()
            .map_or(Ok(()), |backlog| backlog.close())
    }

    fn capture(
        self: &Arc<Self>,
        streams: &mut Vec<Entry>,
        initialized: &mut bool,
    ) -> std::result::Result<(), Failure> {
        if self.state.lock().stopping {
            return Ok(());
        }
        self.host.initialize()?;
        *initialized = true;
        let devices = self.host.devices()?;
        for kind in INPUTS {
            let state = self.state.lock();
            if state.stopping {
                break;
            }
            let wanted = state.source.includes(kind);
            drop(state);
            if wanted {
                streams.push(self.open_input(&devices, kind)?);
            }
        }
        let started = {
            let mut state = self.state.lock();
            let now = self.clock.now();
            state.started = Some(now);
            state.heartbeat = now;
            now
        };
        for entry in &mut *streams {
            let mut state = self.state.lock();
            if state.stopping {
                break;
            }
            {
                let mut route = entry.route.lock();
                if let Route::Failed(error) = &*route {
                    return Err(Failure::Device(error.clone()));
                }
                let index = usize::from(entry.kind == DeviceKind::System);
                route.activate(&mut state.continuity[index], 0.0);
            }
            drop(state);
            entry.input.start()?;
        }
        {
            let mut state = self.state.lock();
            // A startup failure becomes observable to start() only after teardown.
            if state.error.is_none() {
                state.ready = true;
                self.changed.notify_all();
            }
        }
        loop {
            let mut state = self.state.lock();
            self.changed.wait_while_for(
                &mut state,
                |state| !state.stopping && state.requests.is_empty(),
                OWNER_INTERVAL,
            );
            if state.stopping {
                break;
            }
            drop(state);
            self.change_sources(streams);
            let elapsed = {
                let mut state = self.state.lock();
                // A device can block in start/stop while request_stop freezes
                // the timeline. Do not prune or archive past that boundary.
                if state.stopping {
                    break;
                }
                let elapsed = self.clock.now() - started;
                let elapsed = self
                    .options
                    .limit_seconds
                    .map_or(elapsed, |limit| elapsed.min(limit));
                self.prune(&mut state, elapsed);
                elapsed
            };
            if let Some(sink) = self.sink() {
                self.persist(sink, (((elapsed - 0.2) * 10.0).trunc() / 10.0).max(0.0))?;
            }
            if self
                .options
                .limit_seconds
                .is_some_and(|limit| elapsed >= limit)
            {
                break;
            }
            let mut state = self.state.lock();
            if self.clock.now() - state.heartbeat > self.options.idle_seconds {
                state.warn(IDLE_STOP);
                break;
            }
        }
        let duration = {
            let mut state = self.state.lock();
            let stopped_at = *state.stop_at.get_or_insert_with(|| self.clock.now());
            let mut duration = (stopped_at - started).max(0.0);
            if let Some(limit) = self.options.limit_seconds {
                duration = limit.min(duration);
            }
            state.duration = duration;
            state.stopping = true;
            duration
        };
        let mut stop_error = None;
        for entry in streams {
            let result = catch_unwind(AssertUnwindSafe(|| entry.stop()))
                .unwrap_or_else(|_| Err(io::Error::other("音频设备停止异常。")));
            if let Err(error) = result {
                stop_error.get_or_insert(error);
            }
        }
        if let Some(sink) = self.sink() {
            self.persist(sink, duration)?;
        }
        // run() keeps any earlier callback failure ahead of this stop error.
        stop_error.map_or(Ok(()), |error| Err(error.into()))
    }

    fn prune(&self, state: &mut State, elapsed: f64) {
        let cutoff = elapsed - self.options.buffer_seconds;
        for track in &mut state.tracks {
            while track
                .front()
                .is_some_and(|block| block.end_seconds() < cutoff)
            {
                track.pop_front();
            }
        }
    }

    fn samples(&self, start: f64, end: f64) -> Vec<f32> {
        let tracks = {
            let state = self.state.lock();
            state
                .tracks
                .each_ref()
                .map(|track| overlapping(track.iter().cloned(), start, end))
        };
        self.mix_tracks(tracks, start, end)
    }

    fn render_tracks(
        &self,
        tracks: &[Vec<Arc<CapturedBlock>>; 2],
        start: f64,
        end: f64,
    ) -> [Vec<f32>; 2] {
        let pair = tracks
            .each_ref()
            .map(|track| mix_samples(std::slice::from_ref(track), end - start, start, true));
        if let Some(timeline) = self.sources.get()
            && !timeline.is_split()
        {
            timeline.record(start, &pair[0], &pair[1]);
        }
        pair
    }

    fn mix_tracks(&self, tracks: [Vec<Arc<CapturedBlock>>; 2], start: f64, end: f64) -> Vec<f32> {
        if let Some(sources) = self.sources.get() {
            // Same absolute offsets and resampler as the mixed recording. This runs
            // outside the device lock, also for the persisted backlog before pruning.
            let [mic, system] = tracks
                .each_ref()
                .map(|track| mix_samples(std::slice::from_ref(track), end - start, start, true));
            sources.record(start, &mic, &system);
        }
        mix_samples(&tracks, end - start, start, true)
    }

    fn persist(&self, sink: &dyn AudioSink, end: f64) -> Result<()> {
        let mut written = self.written.lock();
        if end - *written > self.options.buffer_seconds - 1.0 {
            return Err(AsrError::new(
                "storage_failed",
                "磁盘归档落后超出缓冲，已停止采集以避免静默丢失录音。",
            ));
        }
        while *written < end - 0.00001 {
            let stop = end.min(*written + 1.0);
            let write = if sink.saves_tracks() {
                let tracks = self
                    .state
                    .lock()
                    .tracks
                    .each_ref()
                    .map(|track| overlapping(track.iter().cloned(), *written, stop));
                let [mic, system] = self.render_tracks(&tracks, *written, stop);
                sink.append_tracks(&mic, &system)
            } else {
                sink.append(&self.samples(*written, stop))
            };
            write.map_err(|error| {
                AsrError::new("storage_failed", format!("录音写入磁盘失败：{error}"))
            })?;
            *written = stop;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct UnusedHost;

    impl AudioHost for UnusedHost {
        fn devices(&self) -> io::Result<Vec<Device>> {
            panic!("no devices before stop")
        }
        fn open_input(
            &self,
            _: &Device,
            _: u16,
            _: u32,
            _: usize,
            _: crate::InputCallback,
        ) -> io::Result<Box<dyn AudioInput>> {
            panic!("no inputs before stop")
        }
    }

    #[test]
    fn pre_mix_observation_preserves_pcm_and_absolute_device_times() {
        let recording = Recording::new(
            Arc::new(UnusedHost),
            Arc::new(crate::MonotonicClock::default()),
            "both",
            RecordingOptions::default(),
        )
        .unwrap();
        {
            let mut state = recording.inner.state.lock();
            let [mic, system] = &mut state.tracks;
            mic.push_back(Arc::new(CapturedBlock::new(1., 16000, vec![0.2; 32_000])));
            system.push_back(Arc::new(CapturedBlock::new(2., 16000, vec![0.2; 32_000])));
        }
        let [left, right] = recording.track_window(1., 4.).unwrap();
        assert_eq!(left.len(), 48000);
        assert_eq!((left[0], right[0]), (0.2, 0.));
        assert_eq!((left[16000], right[16000]), (0.2, 0.2));
        assert_eq!((left[32000], right[32000]), (0., 0.2));
        let before = recording.inner.samples(1., 4.);
        let timeline = Arc::new(crate::SourceTimeline::default());
        recording.observe_sources(timeline.clone());
        let after = recording.inner.samples(1., 4.);
        assert_eq!(before, after);
        assert_eq!(
            timeline.classify(1., 2.),
            Some(crate::AudioSource::Microphone)
        );
        assert_eq!(timeline.classify(2., 3.), Some(crate::AudioSource::Mixed));
        assert_eq!(timeline.classify(3., 4.), Some(crate::AudioSource::System));
    }

    #[test]
    fn pruning_expires_the_retired_system_track_and_keeps_the_microphone_block() {
        let capture = Recording::new(
            Arc::new(UnusedHost),
            Arc::new(crate::MonotonicClock::default()),
            "microphone",
            RecordingOptions {
                buffer_seconds: 2.0,
                ..Default::default()
            },
        )
        .unwrap();
        let mut state = capture.inner.state.lock();
        let [microphone, system] = &mut state.tracks;
        microphone.push_back(Arc::new(CapturedBlock::new(3.9, 16000, vec![0.4; 1600])));
        system.push_back(Arc::new(CapturedBlock::new(0.0, 16000, vec![0.8; 1600])));
        capture.inner.prune(&mut state, 4.0);
        let [microphone, system] = &state.tracks;
        assert!(system.is_empty());
        assert_eq!(microphone.len(), 1);
        assert_eq!(microphone[0].offset_seconds(), 3.9);
    }

    #[test]
    fn test_thread_start_failure_does_not_keep_the_device_busy() {
        let capture = Recording::new(
            Arc::new(UnusedHost),
            Arc::new(crate::MonotonicClock::default()),
            "system",
            RecordingOptions::default(),
        )
        .unwrap();
        let error = capture
            .start_with(|_| Err(io::Error::other("can't start new thread")))
            .unwrap_err();
        assert_eq!(error.message, "can't start new thread");
        capture.stop().unwrap();
        capture.request_stop();
        capture.start().unwrap();
        capture.stop().unwrap();
    }
}
