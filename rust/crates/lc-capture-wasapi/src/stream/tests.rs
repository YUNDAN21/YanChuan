use std::sync::Arc;

use super::*;
use crate::packet::CALLBACK_FRAMES;

const WAIT: Duration = Duration::from_secs(2);
const STOP_FAILED: &str = "注入停流错误。";

#[derive(Debug, PartialEq, Eq)]
enum DriverCall {
    Start,
    Stop,
    Reset,
}

struct FakeDriver {
    calls: Sender<DriverCall>,
    pending: bool,
    fail_stop: bool,
}

impl CaptureDriver for FakeDriver {
    fn start(&mut self) -> io::Result<()> {
        self.pending = true;
        let _ = self.calls.send(DriverCall::Start);
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        let _ = self.calls.send(DriverCall::Stop);
        if std::mem::take(&mut self.fail_stop) {
            return Err(io::Error::other(STOP_FAILED));
        }
        Ok(())
    }

    fn reset(&mut self) -> io::Result<()> {
        let _ = self.calls.send(DriverCall::Reset);
        Ok(())
    }

    fn read_packet(&mut self, pcm: &mut Vec<f32>) -> io::Result<Option<PacketFlags>> {
        if std::mem::take(&mut self.pending) {
            pcm.resize(CALLBACK_FRAMES, 0.0);
            return Ok(Some(PacketFlags(0)));
        }
        Ok(None)
    }
}

fn spawn_fake(callback: InputCallback, fail_stop: bool) -> (Input, Receiver<DriverCall>) {
    let (calls, observed) = mpsc::channel();
    let input = Input::spawn(callback, move || {
        Ok(Capture {
            driver: FakeDriver {
                calls,
                pending: false,
                fail_stop,
            },
            interval: Duration::from_millis(1),
            pcm: Vec::new(),
            blocks: CallbackBuffer::new(1),
            running: false,
        })
    })
    .unwrap();
    (input, observed)
}

#[test]
fn callback_stop_stops_resets_and_allows_restart() {
    let (mut input, calls) = spawn_fake(Arc::new(|_| CallbackControl::Stop), false);

    for _ in 0..2 {
        input.start().unwrap();
        for call in [DriverCall::Start, DriverCall::Stop, DriverCall::Reset] {
            assert_eq!(calls.recv_timeout(WAIT).unwrap(), call);
        }
        input.stop().unwrap();
    }
    input.close().unwrap();
    assert_eq!(calls.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn callback_stop_failure_is_reported_to_the_callback_and_caller() {
    let (errors, observed) = mpsc::channel();
    let callback: InputCallback = Arc::new(move |event| {
        if let InputEvent::Error(error) = event {
            errors.send(error).unwrap();
        }
        CallbackControl::Stop
    });
    let (mut input, _calls) = spawn_fake(callback, true);
    input.start().unwrap();
    assert_eq!(
        observed.recv_timeout(WAIT).unwrap().to_string(),
        STOP_FAILED
    );
    assert_eq!(input.stop().unwrap_err().to_string(), STOP_FAILED);
}

#[test]
fn callback_drop_panic_is_returned_by_the_worker() {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("injected callback drop panic");
        }
    }

    let state = PanicOnDrop;
    let callback: InputCallback = Arc::new(move |_| {
        let _ = &state;
        CallbackControl::Continue
    });
    let (mut input, _calls) = spawn_fake(callback, false);
    input.request(Command::Close).unwrap().unwrap();

    let result = input
        .worker
        .take()
        .unwrap()
        .join()
        .expect("panic escaped worker");
    assert_eq!(result.unwrap_err().to_string(), WORKER_PANIC);
}

#[test]
fn initial_format_retry_accepts_invalid_argument_only_for_loopback() {
    for kind in [DeviceKind::Microphone, DeviceKind::System] {
        assert!(retry_mix_format(AUDCLNT_E_UNSUPPORTED_FORMAT, kind));
        assert_eq!(
            retry_mix_format(E_INVALIDARG, kind),
            kind == DeviceKind::System
        );
        assert!(!retry_mix_format(
            windows::Win32::Foundation::E_ACCESSDENIED,
            kind
        ));
    }
}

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
