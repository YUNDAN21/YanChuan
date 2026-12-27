use std::io;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lc_capture::{
    AudioInput, CallbackControl, ContinuityEvent, Device, DeviceKind, InputCallback, InputEvent,
    TimedInputCallback,
};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Media::Audio::{
    AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient,
    IAudioClient, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::core::{HRESULT, PCWSTR};

use crate::device::{Apartment, activate, device_error, enumerator, input_error, mix_format};
use crate::packet::{CallbackBuffer, PacketFlags, PacketFormat, PacketInfo, PacketTracker};

const BUFFER_DURATION_100NS: i64 = 1_000_000;

type Reply = Sender<io::Result<()>>;

enum Command {
    Run(Reply),
    Halt(Reply),
    Close(Reply),
}

pub(crate) struct Input {
    commands: Sender<Command>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl Input {
    pub(crate) fn open(
        device: Device,
        channels: u16,
        callback: InputCallback,
        timing: Option<(TimedInputCallback, f64)>,
    ) -> io::Result<Self> {
        Self::spawn(callback, move || {
            let mut capture =
                Capture::open(&device, channels).map_err(|error| input_error(&device, error))?;
            capture.timing = timing;
            Ok(capture)
        })
    }

    fn spawn<D: CaptureDriver>(
        callback: InputCallback,
        open: impl FnOnce() -> io::Result<Capture<D>> + Send + 'static,
    ) -> io::Result<Self> {
        let (commands, receive) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("wasapi-input".into())
            .spawn(move || {
                // The callback and all other captures must also drop inside this boundary.
                contain_panic(
                    move || worker(open, &callback, &receive, &ready),
                    WORKER_PANIC,
                )
            })?;
        let mut input = Self {
            commands,
            worker: Some(worker),
        };
        if let Err(error) = opened.recv().unwrap_or_else(|_| Err(closed_input())) {
            // The worker owns all native resources, including those acquired before an open error.
            input.join()?;
            return Err(error);
        }
        Ok(input)
    }

    fn request(&self, command: impl FnOnce(Reply) -> Command) -> Option<io::Result<()>> {
        let (reply, result) = mpsc::channel();
        self.commands.send(command(reply)).ok()?;
        result.recv().ok()
    }

    fn join(&mut self) -> io::Result<()> {
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| io::Error::other(WORKER_PANIC))??;
        }
        Ok(())
    }
}

impl AudioInput for Input {
    fn start(&mut self) -> io::Result<()> {
        self.request(Command::Run)
            .unwrap_or_else(|| Err(closed_input()))
    }

    fn stop(&mut self) -> io::Result<()> {
        match self.request(Command::Halt) {
            Some(result) => result,
            None => self.join(),
        }
    }

    fn close(&mut self) -> io::Result<()> {
        let result = self.request(Command::Close).unwrap_or(Ok(()));
        result.and(self.join())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn closed_input() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "音频输入流已关闭。")
}

const WORKER_PANIC: &str = "WASAPI 音频采集线程异常。";

fn contain_panic<T>(run: impl FnOnce() -> io::Result<T>, message: &'static str) -> io::Result<T> {
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(result) => result,
        Err(payload) => {
            // A custom panic payload may itself panic during destruction.
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                std::mem::forget(payload);
            }
            Err(io::Error::other(message))
        }
    }
}

fn dispatch(callback: &InputCallback, event: InputEvent<'_>) -> io::Result<CallbackControl> {
    contain_panic(|| Ok(callback(event)), "音频采集回调异常。")
}

fn report_capture_error(callback: &InputCallback, error: io::Error) -> io::Error {
    // The caller may already be stopping and ignoring callbacks. Return the same error on join.
    let event_error = io::Error::new(error.kind(), error.to_string());
    let _ = dispatch(callback, InputEvent::Error(event_error));
    error
}

fn worker<D: CaptureDriver>(
    open: impl FnOnce() -> io::Result<Capture<D>>,
    callback: &InputCallback,
    commands: &Receiver<Command>,
    ready: &Reply,
) -> io::Result<()> {
    let mut opened = false;
    let result = contain_panic(
        || {
            let mut capture = open()?;
            if ready.send(Ok(())).is_err() {
                return Ok(Ok(()));
            }
            opened = true;
            // Report invalidation before the driver is asked to stop and release the stream.
            let active = contain_panic(|| capture.run(commands, callback), WORKER_PANIC)
                .map_err(|error| report_capture_error(callback, error));
            Ok(active)
        },
        WORKER_PANIC,
    );
    match result {
        Ok(active) => active,
        Err(error) if opened => Err(report_capture_error(callback, error)),
        Err(error) => {
            let _ = ready.send(Err(error));
            Ok(())
        }
    }
}

trait CaptureDriver {
    fn start(&mut self) -> io::Result<()>;
    fn stop(&mut self) -> io::Result<()>;
    fn reset(&mut self) -> io::Result<()>;
    fn read_packet(&mut self, pcm: &mut Vec<f32>) -> io::Result<Option<PacketInfo>>;
}

struct Capture<D: CaptureDriver> {
    driver: D,
    interval: Duration,
    pcm: Vec<f32>,
    blocks: CallbackBuffer,
    timing: Option<(TimedInputCallback, f64)>,
    tracker: PacketTracker,
    rate: u32,
    running: bool,
}

struct WasapiStream {
    // Release the service and client before uninitializing COM on the worker.
    reader: IAudioCaptureClient,
    client: IAudioClient,
    format: PacketFormat,
    device: Device,
    _apartment: Apartment,
}

fn retry_mix_format(code: HRESULT, kind: DeviceKind) -> bool {
    code == AUDCLNT_E_UNSUPPORTED_FORMAT || (kind == DeviceKind::System && code == E_INVALIDARG)
}

impl Capture<WasapiStream> {
    fn open(device: &Device, channels: u16) -> io::Result<Self> {
        let apartment =
            Apartment::mta().map_err(|error| device_error("初始化采集线程 COM", error))?;
        let enumerator = enumerator()?;
        let id: Vec<_> = device.id.encode_utf16().chain([0]).collect();
        // SAFETY: The ID is NUL-terminated and remains valid for this call.
        let endpoint = unsafe { enumerator.GetDevice(PCWSTR(id.as_ptr())) }
            .map_err(|error| device_error("打开所选音频端点", error))?;
        let mut client = activate(&endpoint)?;
        let mix = mix_format(&client)?;
        // SAFETY: GetMixFormat returned a valid WAVEFORMATEX header.
        let native = unsafe { *mix.as_ptr() };
        if native.nSamplesPerSec != device.sample_rate || native.nChannels.min(2) != channels {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "音频设备混音格式已更改，请重新选择设备。",
            ));
        }

        let block_align = channels * size_of::<f32>() as u16;
        let requested = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: channels,
            nSamplesPerSec: device.sample_rate,
            nAvgBytesPerSec: device
                .sample_rate
                .checked_mul(u32::from(block_align))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "音频设备的采样率无效。")
                })?,
            nBlockAlign: block_align,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let loopback = match device.kind {
            DeviceKind::System => AUDCLNT_STREAMFLAGS_LOOPBACK,
            DeviceKind::Microphone => 0,
        };
        // SAFETY: The client is fresh, requested is a live WAVEFORMATEX, and shared mode uses zero periodicity.
        let opened = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                loopback
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_DURATION_100NS,
                0,
                &requested,
                None,
            )
        };
        let format = match opened {
            Ok(()) => PacketFormat::new(requested, None, channels)?,
            Err(error) if retry_mix_format(error.code(), device.kind) => {
                let subtype = if u32::from(native.wFormatTag) == WAVE_FORMAT_EXTENSIBLE
                    && usize::from(native.cbSize)
                        >= size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()
                {
                    // SAFETY: The extensible mix-format header declares the full extension.
                    Some(unsafe { (*mix.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()).SubFormat })
                } else {
                    None
                };
                let format = PacketFormat::new(native, subtype, channels)?;
                // A failed initialization can leave the previous client unusable for retries.
                client = activate(&endpoint)?;
                // SAFETY: This is a fresh client and the complete mix format is still allocated.
                unsafe {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        loopback,
                        BUFFER_DURATION_100NS,
                        0,
                        mix.as_ptr(),
                        None,
                    )
                }
                .map_err(|error| device_error("以原声道打开音频输入流", error))?;
                format
            }
            Err(error) => return Err(device_error("打开音频输入流", error)),
        };
        let mut period = 0;
        // SAFETY: The output points to a writable i64, and the client stays on this thread.
        unsafe { client.GetDevicePeriod(Some(&mut period), None) }
            .map_err(|error| device_error("读取设备处理周期", error))?;
        // SAFETY: The client is initialized for capture, including render loopback.
        let reader = unsafe { client.GetService() }
            .map_err(|error| device_error("获取音频采集服务", error))?;
        Ok(Self {
            driver: WasapiStream {
                reader,
                client,
                format,
                device: device.clone(),
                _apartment: apartment,
            },
            interval: Duration::from_micros((period / 20).max(1_000) as u64),
            pcm: Vec::new(),
            blocks: CallbackBuffer::new(channels),
            timing: None,
            tracker: PacketTracker::default(),
            rate: device.sample_rate,
            running: false,
        })
    }
}

impl<D: CaptureDriver> Capture<D> {
    fn run(&mut self, commands: &Receiver<Command>, callback: &InputCallback) -> io::Result<()> {
        let mut next = None;
        loop {
            let command = if !self.running {
                match commands.recv() {
                    Ok(command) => command,
                    Err(_) => return Ok(()),
                }
            } else {
                match commands.try_recv() {
                    Ok(command) => command,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                    Err(TryRecvError::Empty) => {
                        if let Some(info) = self.driver.read_packet(&mut self.pcm)? {
                            if self.deliver_packet(callback, info, &mut next)? == CallbackControl::Stop {
                                self.stop(callback, None)?;
                            }
                            continue;
                        }

                        // An idle loopback endpoint may produce no packets. Wait for the
                        // next poll while keeping commands responsive.
                        match commands.recv_timeout(self.interval) {
                            Ok(command) => command,
                            Err(RecvTimeoutError::Timeout) => continue,
                            Err(RecvTimeoutError::Disconnected) => return Ok(()),
                        }
                    }
                }
            };
            match command {
                Command::Run(reply) => {
                    if !self.running {
                        next = None;
                    }
                    let _ = reply.send(self.start());
                }
                Command::Halt(reply) => {
                    let result = self.stop(callback, Some(&mut next));
                    let stopped = result.is_ok();
                    let _ = reply.send(result);
                    if !stopped {
                        return Ok(());
                    }
                }
                Command::Close(reply) => {
                    let _ = reply.send(self.stop(callback, Some(&mut next)));
                    return Ok(());
                }
            }
        }
    }

    fn start(&mut self) -> io::Result<()> {
        if !self.running {
            self.driver.start()?;
            self.tracker = PacketTracker::default();
            self.running = true;
        }
        Ok(())
    }

    fn deliver_packet(
        &mut self,
        callback: &InputCallback,
        info: PacketInfo,
        next: &mut Option<f64>,
    ) -> io::Result<CallbackControl> {
        if info.frames == 0 {
            return Ok(CallbackControl::Continue);
        }
        let frames = info.frames as usize;
        let qpc = info.qpc_100ns as f64 / 10_000_000.;
        let issue = self.tracker.observe(info, self.rate);
        if let Some(issue) = issue
            && dispatch(callback, InputEvent::Continuity(issue))?
                == CallbackControl::Stop
        {
            return Ok(CallbackControl::Stop);
        }
        let control = if let Some((timed, offset)) = &self.timing {
            // Deliver whole driver packets to the recorder. A 1024-frame
            // batch can straddle both a real gap and a switch boundary.
            let start = packet_start(*next, qpc + offset, self.rate, issue);
            *next = start.map(|t| t + frames as f64 / f64::from(self.rate));
            let event = InputEvent::Pcm {
                interleaved: &self.pcm,
                frames,
                channels: (self.pcm.len() / frames) as u16,
                flags: 0,
            };
            contain_panic(|| Ok(timed(event, start)), "音频采集回调异常。")?
        } else {
            self.blocks
                .push(&self.pcm, 0, |event| dispatch(callback, event))?
        };
        Ok(control)
    }

    fn stop(&mut self, callback: &InputCallback, drain: Option<&mut Option<f64>>) -> io::Result<()> {
        if self.running {
            self.driver.stop()?;
            self.running = false;
            // Once stopped the queue is finite. Drain before Reset unless the
            // callback itself requested a stop at its frozen boundary.
            if let Some(next) = drain {
                let mut packets = 0;
                while let Some(info) = self.driver.read_packet(&mut self.pcm)? {
                    packets += 1;
                    if packets > 4096 {
                        return Err(io::Error::other("音频输入流停止后仍持续返回数据。"));
                    }
                    if self.deliver_packet(callback, info, next)? == CallbackControl::Stop {
                        break;
                    }
                }
            }
            self.blocks.flush(|event| dispatch(callback, event))?;
            self.driver.reset()?;
        }
        Ok(())
    }
}

// Ignore short-term QPC jitter on a continuous device. Loopback can go idle
// without advancing its position, so re-anchor on a real gap in wall time.
fn packet_start(
    next: Option<f64>,
    time: f64,
    rate: u32,
    issue: Option<ContinuityEvent>,
) -> Option<f64> {
    let expected = match issue {
        Some(ContinuityEvent::Anomaly {
            timestamp_error: true,
            ..
        }) => return next,
        Some(ContinuityEvent::Anomaly {
            missing_frames: Some(n),
            ..
        }) => next.map(|t| t + n as f64 / f64::from(rate)),
        Some(_) => return Some(next.map_or(time, |t| t.max(time))),
        None => next,
    };
    // A slow device clock must never move the next packet into a block
    // already delivered. Only a forward jump can represent loopback idle.
    Some(expected.filter(|t| time - t < 0.020).unwrap_or(time))
}

impl WasapiStream {
    fn error(&self, operation: &str, error: windows::core::Error) -> io::Error {
        input_error(&self.device, device_error(operation, error))
    }
}

impl CaptureDriver for WasapiStream {
    fn start(&mut self) -> io::Result<()> {
        // SAFETY: The initialized client is accessed only by this worker thread.
        unsafe { self.client.Start() }.map_err(|error| self.error("启动音频输入流", error))
    }

    fn stop(&mut self) -> io::Result<()> {
        // SAFETY: No packet is held and all client operations run on this worker.
        unsafe { self.client.Stop() }.map_err(|error| self.error("停止音频输入流", error))
    }

    fn reset(&mut self) -> io::Result<()> {
        // SAFETY: The stream is now stopped. Reset discards unread packets before restart.
        unsafe { self.client.Reset() }.map_err(|error| self.error("重置音频输入流", error))
    }

    fn read_packet(&mut self, pcm: &mut Vec<f32>) -> io::Result<Option<PacketInfo>> {
        // SAFETY: The running stream and capture service are owned by this thread.
        let next = unsafe { self.reader.GetNextPacketSize() }
            .map_err(|error| self.error("查询录音缓冲", error))?;
        if next == 0 {
            return Ok(None);
        }

        let mut data = ptr::null_mut();
        let mut frames = 0;
        let mut flags = 0;
        let mut position = 0;
        let mut qpc_100ns = 0;
        // SAFETY: Output pointers are valid. The previous packet has already been released.
        unsafe {
            self.reader.GetBuffer(
                &mut data,
                &mut frames,
                &mut flags,
                Some(&mut position),
                Some(&mut qpc_100ns),
            )
        }
        .map_err(|error| self.error("读取录音缓冲", error))?;
        if frames == 0 {
            return Ok(None);
        }

        let packet = Packet {
            reader: &self.reader,
            frames,
        };
        let flags = PacketFlags(flags);
        let frames = frames as usize;
        let bytes = if flags.silent() {
            None
        } else {
            let size = self
                .format
                .packet_bytes(frames)
                .filter(|_| !data.is_null())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "音频设备返回了无效的 PCM 帧。")
                })?;
            // SAFETY: GetBuffer supplies frames * nBlockAlign bytes until ReleaseBuffer.
            // The non-silent pointer and size were checked above.
            Some(unsafe { std::slice::from_raw_parts(data, size) })
        };
        self.format.decode(bytes, frames, pcm);
        packet
            .release()
            .map_err(|error| self.error("释放录音缓冲", error))?;
        Ok(Some(PacketInfo {
            flags,
            frames: frames as u32,
            position,
            qpc_100ns,
        }))
    }
}

impl<D: CaptureDriver> Drop for Capture<D> {
    fn drop(&mut self) {
        if self.running {
            let _ = self.driver.stop();
        }
    }
}

struct Packet<'a> {
    reader: &'a IAudioCaptureClient,
    frames: u32,
}

impl Packet<'_> {
    fn release(mut self) -> windows::core::Result<()> {
        let frames = std::mem::take(&mut self.frames);
        // SAFETY: This packet belongs to this capture client and was acquired on this thread.
        unsafe { self.reader.ReleaseBuffer(frames) }
    }
}

impl Drop for Packet<'_> {
    fn drop(&mut self) {
        if self.frames != 0 {
            // SAFETY: The outstanding WASAPI packet is released on its acquisition thread.
            let _ = unsafe { self.reader.ReleaseBuffer(self.frames) };
        }
    }
}

#[cfg(test)]
mod tests;
