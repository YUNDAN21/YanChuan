use std::io;
use std::ptr::NonNull;

use lc_capture::{
    AudioHost, AudioInput, Clock, Device, DeviceKind, InputCallback, TimedInputCallback,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_UNSUPPORTED_FORMAT,
    DEVICE_STATE_ACTIVE, EDataFlow, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantClear, PropVariantToStringAlloc,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::core::{Error, PCWSTR};

use crate::packet::CALLBACK_FRAMES;
use crate::stream::Input;

/// Enumerates active endpoints and opens each input on its own WASAPI worker.
#[derive(Debug, Default)]
pub struct WasapiHost;

impl AudioHost for WasapiHost {
    fn devices(&self) -> io::Result<Vec<Device>> {
        let _apartment = Apartment::for_enumeration()?;
        let enumerator = enumerator()?;
        let mut devices = Vec::new();
        for (flow, kind) in [
            (eCapture, DeviceKind::Microphone),
            (eRender, DeviceKind::System),
        ] {
            let default = default_id(&enumerator, flow);
            // SAFETY: This thread has a COM apartment and owns the enumerator and collection.
            let endpoints = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
                .map_err(|error| device_error("枚举活动音频端点", error))?;
            // SAFETY: The collection remains valid for this iteration.
            let count = unsafe { endpoints.GetCount() }
                .map_err(|error| device_error("读取音频端点数量", error))?;
            devices.extend(collect_devices(count, |index| {
                // SAFETY: The index is within the endpoint collection obtained above.
                let endpoint = unsafe { endpoints.Item(index) }
                    .map_err(|error| device_error("读取音频端点", error))?;
                let id = endpoint_id(&endpoint)?;
                let name = friendly_name(&endpoint)?;
                let client = activate(&endpoint)?;
                let mix = mix_format(&client)?;
                // SAFETY: The task allocation contains a WAVEFORMATEX header.
                let format = unsafe { *mix.as_ptr() };
                Ok(Device {
                    default: default.as_deref() == Some(id.as_str()),
                    id,
                    name,
                    kind,
                    sample_rate: format.nSamplesPerSec,
                    channels: format.nChannels,
                })
            }));
        }
        Ok(devices)
    }

    fn open_input(
        &self,
        device: &Device,
        channels: u16,
        sample_rate: u32,
        frames_per_buffer: usize,
        callback: InputCallback,
    ) -> io::Result<Box<dyn AudioInput>> {
        validate_input(device, channels, sample_rate, frames_per_buffer)?;
        Ok(Box::new(Input::open(
            device.clone(),
            channels,
            callback,
            None,
        )?))
    }

    fn open_timed_input(
        &self,
        device: &Device,
        channels: u16,
        clock: &dyn Clock,
        callback: TimedInputCallback,
    ) -> io::Result<Box<dyn AudioInput>> {
        validate_input(device, channels, device.sample_rate, CALLBACK_FRAMES)?;
        let qpc = crate::PerformanceCounterClock::new()?;
        let offset = clock.now() - qpc.now();
        let events = callback.clone();
        Ok(Box::new(Input::open(
            device.clone(),
            channels,
            std::sync::Arc::new(move |event| events(event, None)),
            Some((callback, offset)),
        )?))
    }
}

fn validate_input(
    device: &Device,
    channels: u16,
    sample_rate: u32,
    frames_per_buffer: usize,
) -> io::Result<()> {
    if frames_per_buffer != CALLBACK_FRAMES
        || channels == 0
        || channels != device.channels.min(2)
        || sample_rate == 0
        || sample_rate != device.sample_rate
        || device.id.is_empty()
        || device.id.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "WASAPI 音频输入参数无效。",
        ));
    }
    Ok(())
}

fn collect_devices(
    count: u32,
    query: impl FnMut(u32) -> io::Result<Device>,
) -> impl Iterator<Item = Device> {
    (0..count)
        .map(query)
        .filter_map(Result::ok)
        .filter(|device| device.channels > 0 && device.sample_rate > 0)
}

pub(crate) struct Apartment;

impl Apartment {
    pub(crate) fn mta() -> windows::core::Result<Self> {
        // SAFETY: This call initializes COM only on the current thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }

    fn for_enumeration() -> io::Result<Option<Self>> {
        match Self::mta() {
            Ok(apartment) => Ok(Some(apartment)),
            // An existing STA is sufficient for endpoint enumeration.
            Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(None),
            Err(error) => Err(device_error("初始化 WASAPI 设备枚举", error)),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Every Apartment balances one successful call on its own thread.
        unsafe { CoUninitialize() };
    }
}

pub(crate) fn enumerator() -> io::Result<IMMDeviceEnumerator> {
    // SAFETY: The caller has a COM apartment. The class implements IMMDeviceEnumerator.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
        .map_err(|error| device_error("创建设备枚举器", error))
}

fn default_id(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Option<String> {
    // SAFETY: The enumerator is live and flow is a capture or render direction.
    unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
        .ok()
        .and_then(|endpoint| endpoint_id(&endpoint).ok())
}

fn endpoint_id(endpoint: &IMMDevice) -> io::Result<String> {
    // SAFETY: The endpoint is live. WASAPI transfers ownership of the ID string.
    let id = unsafe { endpoint.GetId() }.map_err(|error| device_error("读取音频端点 ID", error))?;
    // SAFETY: GetId transferred a NUL-terminated string allocated by CoTaskMemAlloc.
    wide_string(unsafe { TaskMem::from_raw(id.0) }?)
}

struct Property(PROPVARIANT);

impl Drop for Property {
    fn drop(&mut self) {
        // SAFETY: This is the initialized variant owned by this value.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

fn friendly_name(endpoint: &IMMDevice) -> io::Result<String> {
    // SAFETY: The endpoint is live, and the store is opened read-only.
    let store = unsafe { endpoint.OpenPropertyStore(STGM_READ) }
        .map_err(|error| device_error("打开音频端点属性", error))?;
    // SAFETY: The store is live and the property key has static storage.
    let property = Property(
        unsafe { store.GetValue(&PKEY_Device_FriendlyName) }
            .map_err(|error| device_error("读取音频端点显示名称", error))?,
    );
    // SAFETY: The variant is initialized and remains alive during conversion.
    let name = unsafe { PropVariantToStringAlloc(&property.0) }
        .map_err(|error| device_error("转换音频端点显示名称", error))?;
    // SAFETY: PropVariantToStringAlloc transferred a NUL-terminated task allocation.
    wide_string(unsafe { TaskMem::from_raw(name.0) }?)
}

fn wide_string(value: TaskMem<u16>) -> io::Result<String> {
    // SAFETY: Both callers supply NUL-terminated strings returned by the Windows API.
    unsafe { PCWSTR(value.as_ptr()).to_string() }.map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "音频端点返回了无效的 UTF-16 字符串。",
        )
    })
}

pub(crate) fn activate(endpoint: &IMMDevice) -> io::Result<IAudioClient> {
    // SAFETY: The caller owns an endpoint in an initialized COM apartment.
    unsafe { endpoint.Activate(CLSCTX_ALL, None) }
        .map_err(|error| device_error("激活音频端点", error))
}

pub(crate) fn mix_format(client: &IAudioClient) -> io::Result<TaskMem<WAVEFORMATEX>> {
    // SAFETY: GetMixFormat accepts activated clients both before and after stream initialization.
    let format = unsafe { client.GetMixFormat() }
        .map_err(|error| device_error("读取设备混音格式", error))?;
    // SAFETY: GetMixFormat transferred the returned format allocation to the caller.
    unsafe { TaskMem::from_raw(format) }
}

pub(crate) struct TaskMem<T>(NonNull<T>);

impl<T> TaskMem<T> {
    /// Takes ownership of a non-null pointer allocated by the COM task allocator.
    unsafe fn from_raw(ptr: *mut T) -> io::Result<Self> {
        NonNull::new(ptr)
            .map(Self)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "WASAPI 返回了空指针。"))
    }

    pub(crate) fn as_ptr(&self) -> *const T {
        self.0.as_ptr()
    }
}

impl<T> Drop for TaskMem<T> {
    fn drop(&mut self) {
        // SAFETY: The Windows API allocated this pointer with the COM task allocator.
        unsafe { CoTaskMemFree(Some(self.as_ptr().cast())) };
    }
}

pub(crate) fn device_error(operation: &str, error: Error) -> io::Error {
    let code = error.code();
    let (kind, message) = match code {
        AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => (
            io::ErrorKind::NotConnected,
            "音频设备已断开或配置已更改。".into(),
        ),
        AUDCLNT_E_UNSUPPORTED_FORMAT => (
            io::ErrorKind::Unsupported,
            "音频设备不支持所请求的格式。".into(),
        ),
        E_ACCESSDENIED => (
            io::ErrorKind::PermissionDenied,
            "没有访问音频设备的权限。".into(),
        ),
        code if code == ERROR_NOT_FOUND.to_hresult() => {
            (io::ErrorKind::NotFound, "找不到音频端点。".into())
        }
        _ => (io::ErrorKind::Other, error.message()),
    };
    io::Error::new(
        kind,
        format!("{operation}失败：{message} (0x{:08X})", code.0 as u32),
    )
}

pub(crate) fn input_error(device: &Device, error: io::Error) -> io::Error {
    if error.kind() != io::ErrorKind::NotConnected {
        return error;
    }
    let label = match device.kind {
        DeviceKind::Microphone => "麦克风",
        DeviceKind::System => "系统声音",
    };
    io::Error::new(error.kind(), format!("{label}「{}」：{error}", device.name))
}

#[cfg(test)]
mod tests;
