use std::sync::Arc;

use super::*;

#[test]
fn callback_panic_returns_a_capture_error() {
    let callback: InputCallback = Arc::new(|_| panic!("injected callback panic"));
    let error = dispatch(
        &callback,
        InputEvent::Pcm {
            interleaved: &[0.0],
            frames: 1,
            channels: 1,
            flags: 0,
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "音频采集回调异常。");
}
