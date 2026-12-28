#![cfg(windows)]

use lc_capture::list_devices;
use lc_capture_wasapi::WasapiHost;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}

#[test]
#[ignore = "requires access to the user's Windows endpoints"]
fn enumerate_active_endpoints() {
    if std::env::var("LC_ENUMERATE_DEVICES").as_deref() != Ok("1") {
        return;
    }
    // SAFETY: These flags suppress critical-error, fault, and missing-file dialogs.
    unsafe { SetErrorMode(0x0001 | 0x0002 | 0x8000) };
    let devices = list_devices(&WasapiHost).expect("WASAPI endpoint enumeration");
    println!("{} active endpoints", devices.len());
    for device in &devices {
        println!("{device:?}");
    }
}
