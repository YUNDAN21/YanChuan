use std::io;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lc_capture::{AudioInput, CallbackControl, Device, DeviceKind, InputCallback, InputEvent};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient,
    IAudioClient, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::core::PCWSTR;

use crate::device::{Apartment, activate, device_error, enumerator, mix_format};
use crate::packet::{CallbackBuffer, PacketFlags, PacketFormat};

const BUFFER_DURATION_100NS: i64 = 1_000_000;

type Reply = Sender<io::Result<()>>;

enum Command {
    Run(Reply),
    Halt(Reply),
    Close(Reply),
}

pub(crate) struct Input {
    commands: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl Input {
    pub(crate) fn open(device: Device, channels: u16, callback: InputCallback) -> io::Result<Self> {
        let (commands, receive) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("wasapi-input".into())
            .spawn(move || {
                worker(device, channels, &callback, &receive, &ready);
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
            worker.join().map_err(|_| worker_panic())?;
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

fn worker_panic() -> io::Error {
    io::Error::other("WASAPI 音频采集线程异常。")
}

fn dispatch(callback: &InputCallback, event: InputEvent<'_>) -> io::Result<CallbackControl> {
    catch_unwind(AssertUnwindSafe(|| callback(event)))
        .map_err(|_| io::Error::other("音频采集回调异常。"))
}

fn worker(
    device: Device,
    channels: u16,
    callback: &InputCallback,
    commands: &Receiver<Command>,
    ready: &Reply,
) {
    let mut opened = false;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _apartment =
            Apartment::mta().map_err(|error| device_error("初始化采集线程 COM", error))?;
        let mut capture = Capture::open(&device, channels)?;
        if ready.send(Ok(())).is_err() {
            return Ok(());
        }
        opened = true;
        let active = catch_unwind(AssertUnwindSafe(|| capture.run(commands, callback)));
        if let Err(error) = active.unwrap_or_else(|_| Err(worker_panic())) {
            // Report invalidation before the driver is asked to stop and release the stream.
            let _ = dispatch(callback, InputEvent::Error(error));
        }
        Ok(())
    }));
    if let Err(error) = result.unwrap_or_else(|_| Err(worker_panic())) {
        if opened {
            let _ = dispatch(callback, InputEvent::Error(error));
        } else {
            let _ = ready.send(Err(error));
        }
    }
}

struct Capture {
    // Release the service interface before releasing its associated IAudioClient.
    reader: IAudioCaptureClient,
    client: IAudioClient,
    format: PacketFormat,
    interval: Duration,
    pcm: Vec<f32>,
    blocks: CallbackBuffer,
    running: bool,
}

impl Capture {
    fn open(device: &Device, channels: u16) -> io::Result<Self> {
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
            Err(error) if error.code() == AUDCLNT_E_UNSUPPORTED_FORMAT => {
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
            reader,
            client,
            format,
            interval: Duration::from_micros((period / 20).max(1_000) as u64),
            pcm: Vec::new(),
            blocks: CallbackBuffer::new(channels),
            running: false,
        })
    }

    fn run(&mut self, commands: &Receiver<Command>, callback: &InputCallback) -> io::Result<()> {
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
                        if let Some(flags) = self.read_packet()? {
                            if self
                                .blocks
                                .push(&self.pcm, flags.callback_flags(), |event| {
                                    dispatch(callback, event)
                                })?
                                == CallbackControl::Stop
                            {
                                return Ok(());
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
                    let _ = reply.send(self.start());
                }
                Command::Halt(reply) => {
                    let result = self.stop();
                    let stopped = result.is_ok();
                    let _ = reply.send(result);
                    if !stopped {
                        return Ok(());
                    }
                }
                Command::Close(reply) => {
                    let _ = reply.send(self.stop());
                    return Ok(());
                }
            }
        }
    }

    fn start(&mut self) -> io::Result<()> {
        if !self.running {
            // SAFETY: The initialized client is accessed only by this worker thread.
            unsafe { self.client.Start() }
                .map_err(|error| device_error("启动音频输入流", error))?;
            self.running = true;
        }
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        if self.running {
            // SAFETY: No packet is held and all client operations run on this worker.
            unsafe { self.client.Stop() }.map_err(|error| device_error("停止音频输入流", error))?;
            self.running = false;
            self.blocks.clear();
            // SAFETY: The stream is now stopped. Reset discards unread packets before restart.
            unsafe { self.client.Reset() }
                .map_err(|error| device_error("重置音频输入流", error))?;
        }
        Ok(())
    }

    fn read_packet(&mut self) -> io::Result<Option<PacketFlags>> {
        // SAFETY: The running stream and capture service are owned by this thread.
        let next = unsafe { self.reader.GetNextPacketSize() }
            .map_err(|error| device_error("查询录音缓冲", error))?;
        if next == 0 {
            return Ok(None);
        }

        let mut data = ptr::null_mut();
        let mut frames = 0;
        let mut flags = 0;
        // SAFETY: Output pointers are valid. The previous packet has already been released.
        unsafe {
            self.reader
                .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
        }
        .map_err(|error| device_error("读取录音缓冲", error))?;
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
        self.format.decode(bytes, frames, &mut self.pcm);
        packet.release()?;
        Ok(Some(flags))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.running {
            // SAFETY: Any acquired packet has been released before this client is dropped.
            let _ = unsafe { self.client.Stop() };
        }
    }
}

struct Packet<'a> {
    reader: &'a IAudioCaptureClient,
    frames: u32,
}

impl Packet<'_> {
    fn release(mut self) -> io::Result<()> {
        let frames = std::mem::take(&mut self.frames);
        // SAFETY: This packet belongs to this capture client and was acquired on this thread.
        unsafe { self.reader.ReleaseBuffer(frames) }
            .map_err(|error| device_error("释放录音缓冲", error))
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
