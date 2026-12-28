use std::io::{self, Write};

pub(crate) fn error(message: &str) {
    let timestamp = local_timestamp();
    let _ = writeln!(
        io::stderr().lock(),
        "{timestamp} ERROR livecaptions_backend.__main__: {message}"
    );
}

#[cfg(windows)]
fn local_timestamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut SYSTEMTIME);
    }

    let mut time = SYSTEMTIME::default();
    // SAFETY: GetLocalTime writes one SYSTEMTIME into this live, writable value.
    unsafe { GetLocalTime(&mut time) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds,
    )
}

#[cfg(not(windows))]
fn local_timestamp() -> String {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", elapsed.as_secs(), elapsed.subsec_millis())
}
