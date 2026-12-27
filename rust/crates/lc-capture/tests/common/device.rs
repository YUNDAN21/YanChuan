#![allow(dead_code)]

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use lc_capture::{
    AudioHost, AudioInput, CallbackControl, Clock, Device, DeviceKind, InputCallback, InputEvent,
    Recording, RecordingOptions, RecordingReceiver,
};
use parking_lot::Mutex;

pub const WAIT: Duration = Duration::from_secs(3);
pub static RECORDING_TEST: Mutex<()> = Mutex::new(());

#[derive(Clone)]
pub struct FakeHost(Arc<HostState>);

struct HostState {
    now: Mutex<f64>,
    callback_time: Mutex<Option<(ThreadId, f64)>>,
    devices: Vec<Device>,
    streams: Mutex<Vec<Arc<FakeStream>>>,
    operations: Mutex<Vec<(&'static str, Option<DeviceKind>, ThreadId)>>,
    gate: Mutex<Option<Gate>>,
    fail_start: Mutex<Option<DeviceKind>>,
    invalidate_on_start: Mutex<Option<DeviceKind>>,
    fail_stop: Mutex<Option<DeviceKind>>,
    panic_on_drop: Mutex<Option<DeviceKind>>,
    fail_enumeration: Mutex<bool>,
}

struct Gate {
    operation: &'static str,
    kind: DeviceKind,
    entered: Sender<()>,
    release: Receiver<()>,
}

pub struct FakeStream {
    kind: DeviceKind,
    pub rate: u32,
    pub channels: u16,
    callback: InputCallback,
    closes: AtomicUsize,
}

pub fn device(kind: DeviceKind, rate: u32, channels: u16) -> Device {
    let id = match kind {
        DeviceKind::Microphone => "0",
        DeviceKind::System => "1",
    };
    Device {
        id: id.into(),
        name: id.into(),
        kind,
        default: true,
        sample_rate: rate,
        channels,
    }
}

impl Default for FakeHost {
    fn default() -> Self {
        Self::new(vec![
            device(DeviceKind::Microphone, 16000, 1),
            device(DeviceKind::System, 16000, 1),
        ])
    }
}

impl FakeHost {
    pub fn new(devices: Vec<Device>) -> Self {
        Self(Arc::new(HostState {
            now: Mutex::new(100.0),
            callback_time: Mutex::default(),
            devices,
            streams: Mutex::default(),
            operations: Mutex::default(),
            gate: Mutex::default(),
            fail_start: Mutex::default(),
            invalidate_on_start: Mutex::default(),
            fail_stop: Mutex::default(),
            panic_on_drop: Mutex::default(),
            fail_enumeration: Mutex::default(),
        }))
    }

    pub fn recording(&self, source: &str, options: RecordingOptions) -> Recording {
        Recording::new(
            Arc::new(self.clone()),
            Arc::new(self.clone()),
            source,
            options,
        )
        .unwrap()
    }

    pub fn time(&self, time: f64) {
        *self.0.now.lock() = time;
    }

    // Publish elapsed time to the owner only after the callback at that time has run.
    pub fn emit_at(&self, time: f64, emit: impl FnOnce()) {
        *self.0.callback_time.lock() = Some((thread::current().id(), time));
        emit();
        *self.0.callback_time.lock() = None;
        self.time(time);
    }

    pub fn fail_start(&self, kind: Option<DeviceKind>) {
        *self.0.fail_start.lock() = kind;
    }

    pub fn invalidate_on_start(&self, kind: DeviceKind) {
        *self.0.invalidate_on_start.lock() = Some(kind);
    }

    pub fn fail_stop(&self, kind: DeviceKind) {
        *self.0.fail_stop.lock() = Some(kind);
    }

    pub fn panic_on_drop(&self, kind: DeviceKind) {
        *self.0.panic_on_drop.lock() = Some(kind);
    }

    pub fn fail_enumeration(&self) {
        *self.0.fail_enumeration.lock() = true;
    }

    pub fn gate(&self, operation: &'static str, kind: DeviceKind) -> (Receiver<()>, Sender<()>) {
        let (entered, waiter) = bounded(1);
        let (release, blocked) = bounded(1);
        *self.0.gate.lock() = Some(Gate {
            operation,
            kind,
            entered,
            release: blocked,
        });
        (waiter, release)
    }

    fn record(&self, operation: &'static str, kind: Option<DeviceKind>) {
        self.0
            .operations
            .lock()
            .push((operation, kind, thread::current().id()));
        let gate = {
            let mut gate = self.0.gate.lock();
            if gate
                .as_ref()
                .is_some_and(|g| g.operation == operation && Some(g.kind) == kind)
            {
                gate.take()
            } else {
                None
            }
        };
        if let Some(gate) = gate {
            gate.entered.send(()).unwrap();
            gate.release.recv_timeout(WAIT).unwrap();
        }
    }

    pub fn operations(&self) -> Vec<(&'static str, Option<DeviceKind>, ThreadId)> {
        self.0.operations.lock().clone()
    }

    pub fn count(&self, operation: &str, kind: DeviceKind) -> usize {
        self.0
            .operations
            .lock()
            .iter()
            .filter(|(op, k, _)| *op == operation && *k == Some(kind))
            .count()
    }

    pub fn assert_all_inputs_closed_once(&self) {
        for stream in self.0.streams.lock().iter() {
            assert_eq!(
                stream.closes.load(Ordering::Relaxed),
                1,
                "{:?}",
                stream.kind
            );
        }
    }

    pub fn latest(&self, kind: DeviceKind) -> Arc<FakeStream> {
        self.0
            .streams
            .lock()
            .iter()
            .rfind(|stream| stream.kind == kind)
            .unwrap()
            .clone()
    }
}

impl Clock for FakeHost {
    fn now(&self) -> f64 {
        if let Some((id, time)) = *self.0.callback_time.lock()
            && id == thread::current().id()
        {
            return time;
        }
        *self.0.now.lock()
    }
}

impl AudioHost for FakeHost {
    fn initialize(&self) -> io::Result<()> {
        self.record("initialize", None);
        Ok(())
    }

    fn devices(&self) -> io::Result<Vec<Device>> {
        self.record("devices", None);
        if *self.0.fail_enumeration.lock() {
            return Err(io::Error::other("enumeration failed"));
        }
        Ok(self.0.devices.clone())
    }

    fn open_input(
        &self,
        device: &Device,
        channels: u16,
        sample_rate: u32,
        frames_per_buffer: usize,
        callback: InputCallback,
    ) -> io::Result<Box<dyn AudioInput>> {
        assert_eq!(frames_per_buffer, 1024);
        assert_eq!(channels, device.channels.min(2));
        assert_eq!(sample_rate, device.sample_rate);
        let stream = Arc::new(FakeStream {
            kind: device.kind,
            rate: sample_rate,
            channels,
            callback,
            closes: AtomicUsize::default(),
        });
        self.0.streams.lock().push(stream.clone());
        self.record("open", Some(device.kind));
        Ok(Box::new(Input {
            host: self.clone(),
            stream,
        }))
    }

    fn terminate(&self) -> io::Result<()> {
        self.record("terminate", None);
        Ok(())
    }
}

struct Input {
    host: FakeHost,
    stream: Arc<FakeStream>,
}

impl AudioInput for Input {
    fn start(&mut self) -> io::Result<()> {
        self.host.record("start", Some(self.stream.kind));
        if *self.host.0.fail_start.lock() == Some(self.stream.kind) {
            return Err(io::Error::other("device denied"));
        }
        if *self.host.0.invalidate_on_start.lock() == Some(self.stream.kind) {
            let stream = self.stream.clone();
            thread::spawn(move || stream.fail("endpoint invalidated during start"))
                .join()
                .unwrap();
        }
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        self.host.record("stop", Some(self.stream.kind));
        if *self.host.0.fail_stop.lock() == Some(self.stream.kind) {
            return Err(io::Error::other("stop failed"));
        }
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        self.host.record("close", Some(self.stream.kind));
        self.stream.closes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        assert_ne!(
            *self.host.0.panic_on_drop.lock(),
            Some(self.stream.kind),
            "input destructor panicked"
        );
    }
}

impl FakeStream {
    pub fn emit(&self, value: f32, seconds: f64) -> CallbackControl {
        let frames = lc_pycompat::round_half_even_i64(seconds * f64::from(self.rate)) as usize;
        self.pcm(&vec![value; frames * usize::from(self.channels)], 0)
    }

    pub fn pcm(&self, samples: &[f32], flags: u32) -> CallbackControl {
        (self.callback)(InputEvent::Pcm {
            interleaved: samples,
            frames: samples.len() / usize::from(self.channels),
            channels: self.channels,
            flags,
        })
    }

    pub fn fail(&self, message: &str) -> CallbackControl {
        (self.callback)(InputEvent::Error(io::Error::other(message)))
    }
}

#[derive(Default)]
pub struct Writer {
    pub bytes: Mutex<Vec<u8>>,
    pub finishes: Mutex<usize>,
}

impl RecordingReceiver for Writer {
    fn append_pcm(&self, pcm: &[u8]) -> io::Result<()> {
        self.bytes.lock().extend_from_slice(pcm);
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        *self.finishes.lock() += 1;
        Ok(())
    }
}

pub fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn assert_pcm(samples: &[f32], value: f32, tolerance: f32) {
    assert!(!samples.is_empty());
    assert!(
        samples
            .iter()
            .all(|sample| (*sample - value).abs() <= tolerance)
    );
}

impl FakeStream {
    pub fn continuity(&self, issue: lc_capture::ContinuityEvent) {
        assert_eq!(
            (self.callback)(InputEvent::Continuity(issue)),
            CallbackControl::Continue
        );
    }
}
