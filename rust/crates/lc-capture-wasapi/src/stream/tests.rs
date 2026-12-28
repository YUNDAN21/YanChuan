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

    fn read_packet(&mut self, pcm: &mut Vec<f32>) -> io::Result<Option<PacketInfo>> {
        if std::mem::take(&mut self.pending) {
            pcm.resize(CALLBACK_FRAMES, 0.0);
            return Ok(Some(PacketInfo {
                flags: PacketFlags(0),
                frames: CALLBACK_FRAMES as u32,
                position: 0,
                qpc_100ns: 100,
            }));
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
            timing: None,
            tracker: PacketTracker::default(),
            rate: 16000,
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

#[test]
fn bad_timestamps_cannot_rewind_an_active_stream() {
    let bad = ContinuityEvent::Anomaly {
        missing_frames: None,
        timestamp_error: true,
    };
    assert_eq!(packet_start(None, 0., 48000, Some(bad)), None);
    assert_eq!(packet_start(Some(1.), 20., 48000, Some(bad)), Some(1.));
    assert_eq!(packet_start(Some(1.), 0.975, 48000, None), Some(1.));
    let gap = ContinuityEvent::Anomaly {
        missing_frames: Some(2400),
        timestamp_error: false,
    };
    assert_eq!(packet_start(Some(1.), 1., 48000, Some(gap)), Some(1.05));
}

#[test]
fn timed_driver_keeps_packets_contiguous_and_reanchors_after_idle() {
    struct Packets {
        cursor: usize,
    }
    impl CaptureDriver for Packets {
        fn start(&mut self) -> io::Result<()> {
            self.cursor = 0;
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn reset(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn read_packet(&mut self, pcm: &mut Vec<f32>) -> io::Result<Option<PacketInfo>> {
            let n = self.cursor;
            if n > 34 {
                return Ok(None);
            }
            self.cursor += 1;
            // A short gap in the device counter, then loopback goes idle
            // without a counter jump. The final packet is shorter than 10 ms.
            let frames = if n == 34 { 117 } else { 480 };
            let position = n * 480 + if n >= 32 { 48 } else { 0 };
            pcm.clear();
            pcm.extend((position..position + frames).map(|x| x as f32));
            Ok(Some(PacketInfo {
                flags: PacketFlags(0),
                frames: frames as u32,
                position: position as u64,
                qpc_100ns: 10_000_000
                    + n as u64 * 100_000
                    + if n >= 32 { 10_000 } else { 0 }
                    + if n >= 33 { 5_000_000 } else { 0 }
                    + if n % 2 == 1 { 100 } else { 0 },
            }))
        }
    }
    let (send, recv) = mpsc::channel();
    let timed: TimedInputCallback = Arc::new(move |event, time| {
        let InputEvent::Pcm { interleaved, .. } = event else {
            panic!()
        };
        send.send((time.unwrap(), interleaved.to_vec())).unwrap();
        CallbackControl::Continue
    });
    let mut input = Input::spawn(Arc::new(|_| CallbackControl::Continue), move || {
        Ok(Capture {
            driver: Packets { cursor: 0 },
            interval: Duration::from_millis(1),
            pcm: vec![],
            blocks: CallbackBuffer::new(1),
            timing: Some((timed, 99.)),
            tracker: PacketTracker::default(),
            rate: 48000,
            running: false,
        })
    })
    .unwrap();
    for _ in 0..2 {
        input.start().unwrap();
        for n in 0..35 {
            let (start, pcm) = recv.recv_timeout(WAIT).unwrap();
            let position = n * 480 + if n >= 32 { 48 } else { 0 };
            let expected = 100. + position as f64 / 48000. + if n >= 33 { 0.50001 } else { 0. };
            assert!((start - expected).abs() < 1e-8);
            assert_eq!(pcm.len(), if n == 34 { 117 } else { 480 });
            assert!(
                pcm.iter()
                    .enumerate()
                    .all(|(i, x)| *x == (position + i) as f32)
            );
        }
        input.stop().unwrap();
        assert!(recv.try_recv().is_err());
    }
}

#[test]
fn restart_and_short_packets_keep_individual_issues_and_exact_pcm() {
    use lc_capture::ContinuityEvent::*;
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
    };
    struct Sequence {
        cursor: usize,
        finished: Sender<()>,
    }
    impl CaptureDriver for Sequence {
        fn start(&mut self) -> io::Result<()> {
            self.cursor = 0;
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn reset(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn read_packet(&mut self, pcm: &mut Vec<f32>) -> io::Result<Option<PacketInfo>> {
            let d = AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32;
            let t = AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32;
            let n = self.cursor;
            self.cursor += 1;
            let Some(&(frames, position, flags)) = [
                (0, 0, d),
                (240, 0, d),
                (240, 252, d),
                (240, 492, d),
                (400, 732, d | t),
                (17, 1132, d),
            ]
            .get(n) else {
                if n == 6 {
                    self.finished.send(()).unwrap();
                }
                return Ok(None);
            };
            pcm.clear();
            pcm.resize(frames as usize, n as f32 / 8.);
            Ok(Some(PacketInfo {
                flags: PacketFlags(flags),
                frames,
                position,
                qpc_100ns: n as u64 * 150000,
            }))
        }
    }
    let (tx, rx) = mpsc::channel();
    let (finished, ready) = mpsc::channel();
    let callback: InputCallback = Arc::new(move |event| {
        match event {
            InputEvent::Continuity(issue) => tx.send((Some(issue), vec![], 0)).unwrap(),
            InputEvent::Pcm {
                interleaved, flags, ..
            } => tx.send((None, interleaved.to_vec(), flags)).unwrap(),
            InputEvent::Error(_) => panic!("unexpected error"),
        }
        CallbackControl::Continue
    });
    let mut input = Input::spawn(callback, move || {
        Ok(Capture {
            driver: Sequence {
                cursor: 0,
                finished,
            },
            interval: Duration::from_millis(1),
            pcm: vec![],
            blocks: CallbackBuffer::new(1),
            timing: None,
            tracker: PacketTracker::default(),
            rate: 16000,
            running: false,
        })
    })
    .unwrap();
    for _ in 0..2 {
        input.start().unwrap();
        ready.recv_timeout(WAIT).unwrap();
        input.stop().unwrap();
        let (mut events, mut samples, mut blocks) = (vec![], vec![], vec![]);
        for (event, pcm, flags) in rx.try_iter() {
            if let Some(event) = event {
                events.push(event);
            } else {
                blocks.push((pcm.len(), flags));
                samples.extend(pcm);
            }
        }
        let unknown = Anomaly {
            missing_frames: None,
            timestamp_error: false,
        };
        assert_eq!(
            events,
            [
                StartDiscontinuity,
                Anomaly {
                    missing_frames: Some(12),
                    timestamp_error: false
                },
                unknown,
                Anomaly {
                    missing_frames: None,
                    timestamp_error: true
                },
                unknown
            ]
        );
        assert_eq!(blocks, [(1024, 0), (113, lc_capture::INPUT_TAIL)]);
        assert_eq!(
            samples,
            [
                vec![0.125; 240],
                vec![0.25; 240],
                vec![0.375; 240],
                vec![0.5; 400],
                vec![0.625; 17]
            ]
            .concat()
        );
    }
    input.close().unwrap();
}

#[test]
fn queued_stop_drains_the_last_timed_packet_before_reset() {
    for close in [false, true] {
        let (calls, observed) = mpsc::channel();
        let (commands, receiver) = mpsc::channel();
        let (reply, result) = mpsc::channel();
        let (received, packets) = mpsc::channel();
        let timed: TimedInputCallback = Arc::new(move |event, start| {
            if let InputEvent::Pcm { frames, .. } = event {
                received.send((frames, start.unwrap())).unwrap();
            }
            CallbackControl::Continue
        });
        let mut capture = Capture {
            driver: FakeDriver { calls, pending: false, fail_stop: false },
            interval: Duration::from_millis(1),
            pcm: vec![],
            blocks: CallbackBuffer::new(1),
            timing: Some((timed, 1.)),
            tracker: PacketTracker::default(),
            rate: 16000,
            running: false,
        };
        capture.start().unwrap();
        commands.send(if close { Command::Close(reply) } else { Command::Halt(reply) }).unwrap();
        drop(commands);
        let callback: InputCallback = Arc::new(|_| CallbackControl::Continue);
        capture.run(&receiver, &callback).unwrap();
        result.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(packets.try_recv().unwrap(), (CALLBACK_FRAMES, 1.00001));
        assert_eq!(observed.try_iter().collect::<Vec<_>>(),
                   [DriverCall::Start, DriverCall::Stop, DriverCall::Reset]);
    }
}
