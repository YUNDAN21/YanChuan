use super::*;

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
