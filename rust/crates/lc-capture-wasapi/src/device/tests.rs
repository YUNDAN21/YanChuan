use super::*;

fn endpoint(id: &str, channels: u16, sample_rate: u32) -> Device {
    Device {
        id: id.into(),
        name: id.into(),
        kind: DeviceKind::Microphone,
        default: id == "default",
        sample_rate,
        channels,
    }
}

#[test]
fn enumeration_skips_bad_endpoints_and_keeps_usable_devices_in_order() {
    let source = [
        Ok(endpoint("first", 1, 44_100)),
        Err(io::Error::other("激活音频端点失败")),
        Ok(endpoint("zero channels", 0, 48_000)),
        Err(io::Error::other("读取设备混音格式失败")),
        Ok(endpoint("zero sample rate", 2, 0)),
        Ok(endpoint("default", 2, 48_000)),
    ];
    let mut source = source.into_iter();
    let devices: Vec<_> =
        collect_devices(source.len() as u32, |_| source.next().unwrap()).collect();
    assert_eq!(
        devices,
        [endpoint("first", 1, 44_100), endpoint("default", 2, 48_000)]
    );
}

#[test]
fn invalidated_input_error_identifies_its_device() {
    let mut device = endpoint("USB Audio", 2, 48_000);
    for (code, kind, label) in [
        (
            AUDCLNT_E_DEVICE_INVALIDATED,
            DeviceKind::Microphone,
            "麦克风",
        ),
        (
            AUDCLNT_E_RESOURCES_INVALIDATED,
            DeviceKind::System,
            "系统声音",
        ),
    ] {
        device.kind = kind;
        let error = input_error(
            &device,
            device_error("读取录音缓冲", Error::from_hresult(code)),
        );
        assert_eq!(error.kind(), io::ErrorKind::NotConnected);
        assert_eq!(
            error.to_string(),
            format!(
                "{label}「USB Audio」：读取录音缓冲失败：音频设备已断开或配置已更改。 (0x{:08X})",
                code.0 as u32
            )
        );
    }
}

#[test]
fn maps_endpoint_errors_to_io_errors_for_capture() {
    for (code, kind, text) in [
        (
            AUDCLNT_E_DEVICE_INVALIDATED,
            io::ErrorKind::NotConnected,
            "音频设备已断开或配置已更改。",
        ),
        (
            AUDCLNT_E_RESOURCES_INVALIDATED,
            io::ErrorKind::NotConnected,
            "音频设备已断开或配置已更改。",
        ),
        (
            AUDCLNT_E_UNSUPPORTED_FORMAT,
            io::ErrorKind::Unsupported,
            "音频设备不支持所请求的格式。",
        ),
        (
            E_ACCESSDENIED,
            io::ErrorKind::PermissionDenied,
            "没有访问音频设备的权限。",
        ),
        (
            ERROR_NOT_FOUND.to_hresult(),
            io::ErrorKind::NotFound,
            "找不到音频端点。",
        ),
    ] {
        let error = device_error("读取录音缓冲", Error::from_hresult(code));
        assert_eq!(error.kind(), kind);
        assert_eq!(
            error.to_string(),
            format!("读取录音缓冲失败：{text} (0x{:08X})", code.0 as u32)
        );
    }
}
