use std::io;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Microphone,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub default: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

/// A final partial callback delivered synchronously while the input stops.
pub const INPUT_TAIL: u32 = 1 << 31;

/// A packet-level report. It carries no PCM and never shifts the sample timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuityEvent {
    StartDiscontinuity,
    Anomaly {
        missing_frames: Option<u64>,
        timestamp_error: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContinuityStats {
    pub starts: u64,
    pub anomalies: u64,
    pub timestamp_errors: u64,
    pub unknown: u64,
    pub missing_frames: u64,
    pub missing_seconds: f64,
}

impl ContinuityStats {
    pub(crate) fn record(&mut self, event: ContinuityEvent, rate: u32) {
        match event {
            ContinuityEvent::StartDiscontinuity => self.starts += 1,
            ContinuityEvent::Anomaly {
                missing_frames,
                timestamp_error,
            } => {
                self.anomalies += 1;
                self.timestamp_errors += u64::from(timestamp_error);
                if let Some(frames) = missing_frames.filter(|_| rate > 0 && !timestamp_error) {
                    self.missing_frames = self.missing_frames.saturating_add(frames);
                    self.missing_seconds += frames as f64 / f64::from(rate);
                } else {
                    self.unknown += 1;
                }
            }
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.starts += other.starts;
        self.anomalies += other.anomalies;
        self.timestamp_errors += other.timestamp_errors;
        self.unknown += other.unknown;
        self.missing_frames = self.missing_frames.saturating_add(other.missing_frames);
        self.missing_seconds += other.missing_seconds;
    }

    pub(crate) fn warning(&self, name: &str) -> String {
        if self.unknown == self.anomalies {
            return format!(
                "{name}音频不连续或时间戳异常共 {} 次（时间戳异常 {} 次），{} 次缺失量未知。",
                self.anomalies, self.timestamp_errors, self.unknown
            );
        }
        format!(
            "{name}音频不连续或时间戳异常共 {} 次（时间戳异常 {} 次），可估算部分缺失 {} 帧（约 {:.2} 毫秒），另有 {} 次缺失量未知。",
            self.anomalies,
            self.timestamp_errors,
            self.missing_frames,
            self.missing_seconds * 1000.,
            self.unknown
        )
    }
}

pub enum InputEvent<'a> {
    Continuity(ContinuityEvent),
    Pcm {
        interleaved: &'a [f32],
        frames: usize,
        channels: u16,
        flags: u32,
    },
    /// A terminal device failure, such as an invalidated WASAPI endpoint.
    Error(io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackControl {
    Continue,
    Stop,
}

pub type InputCallback = Arc<dyn for<'a> Fn(InputEvent<'a>) -> CallbackControl + Send + Sync>;
/// The first PCM frame's timestamp in the recording clock's time base, when known.
pub type TimedInputCallback =
    Arc<dyn for<'a> Fn(InputEvent<'a>, Option<f64>) -> CallbackControl + Send + Sync>;

/// Stream operations, including dropping the stream, run on its owner thread.
/// The backend must stop dispatching callbacks before returning from close.
pub trait AudioInput {
    fn start(&mut self) -> io::Result<()>;
    fn stop(&mut self) -> io::Result<()>;
    fn close(&mut self) -> io::Result<()>;
}

pub trait AudioHost: Send + Sync {
    /// Set up thread-local backend state before using this host.
    fn initialize(&self) -> io::Result<()> {
        Ok(())
    }

    fn devices(&self) -> io::Result<Vec<Device>>;

    /// Open a stopped input. Deliver packets in order per stream. Callbacks
    /// from separate streams may run concurrently on arbitrary threads.
    /// PCM packets must contain exactly `frames * channels` interleaved samples
    /// at the requested rate and report the requested channel count. Capture
    /// requests at most two channels. If the backend must open a wider native
    /// format, it must extract the first requested channels from each frame
    /// before dispatching the callback.
    fn open_input(
        &self,
        device: &Device,
        channels: u16,
        sample_rate: u32,
        frames_per_buffer: usize,
        callback: InputCallback,
    ) -> io::Result<Box<dyn AudioInput>>;

    /// Prefer native timestamped packets. Legacy hosts deliver fixed-size batches.
    fn open_timed_input(
        &self,
        device: &Device,
        channels: u16,
        _clock: &dyn Clock,
        callback: TimedInputCallback,
    ) -> io::Result<Box<dyn AudioInput>> {
        self.open_input(
            device,
            channels,
            device.sample_rate,
            1024,
            Arc::new(move |event| callback(event, None)),
        )
    }

    /// Tear down thread-local state after closing all inputs.
    fn terminate(&self) -> io::Result<()> {
        Ok(())
    }
}

pub trait Clock: Send + Sync {
    /// Monotonic time in seconds, on the same time base for all threads.
    fn now(&self) -> f64;
}

pub struct MonotonicClock(Instant);

impl Default for MonotonicClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for MonotonicClock {
    fn now(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
}
