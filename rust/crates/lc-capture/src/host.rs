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

pub enum InputEvent<'a> {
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
