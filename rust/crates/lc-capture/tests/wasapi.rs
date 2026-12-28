#[path = "common/device.rs"]
mod device;
#[path = "common/temp.rs"]
mod temp;

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::bounded;
use device::{FakeHost, RECORDING_TEST, WAIT, Writer, assert_pcm, device, wait_until};
use lc_capture::DeviceKind::{Microphone, System};
use lc_capture::{
    AudioSink, CallbackControl, CaptureState, CapturedBlock, PcmSpool, Recording, RecordingBacklog,
    RecordingOptions, list_devices, mix_samples,
};
use temp::TempDir;

fn switch(capture: &Recording, source: &str) -> String {
    capture
        .set_source(source)
        .unwrap()
        .wait_timeout(WAIT)
        .unwrap()
        .unwrap()
}

fn active_system(host: &FakeHost) -> Recording {
    let capture = host.recording("system", RecordingOptions::default());
    capture.start().unwrap();
    capture
}

fn assert_window(capture: &Recording, start: f64, end: f64, value: f32) {
    assert_pcm(capture.window(start, end).unwrap().samples(), value, 1e-6);
}

#[test]
fn continuous_batches_do_not_overlap_or_insert_silence() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let pcm: Vec<_> = (1..=2048).map(|n| n as f32 / 4096.).collect();
    host.time(100.128);
    for part in pcm.chunks_exact(1024) {
        host.latest(System).pcm(part, 0);
    }
    capture.stop().unwrap();
    let audio = capture.window(0., 0.128).unwrap();
    assert_eq!(audio.samples().len(), pcm.len());
    assert_eq!(
        audio.samples().iter().zip(&pcm).position(|(a, b)| a != b),
        None
    );
}

#[test]
fn system_recording_matches_whole_signal_across_device_and_archive_boundaries() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::new(vec![device(System, 48000, 2)]);
    let dir = TempDir::new();
    let spool = Arc::new(PcmSpool::new(Some(dir.path().into())));
    let capture = host.recording(
        "system",
        RecordingOptions {
            backlog: Some(spool.clone()),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    let stream = host.latest(System);
    let wave: Vec<_> = (0..48000).map(|i| (i as f32 * 0.037).sin() * 0.4).collect();
    for (i, chunk) in wave.chunks_exact(480).enumerate() {
        host.time(100. + (i + 1) as f64 * 0.01);
        let stereo: Vec<_> = chunk.iter().flat_map(|&x| [x, x]).collect();
        assert_eq!(stream.pcm(&stereo, 0), CallbackControl::Continue);
    }
    capture.stop().unwrap();
    let archived = spool.samples(0., 1.).unwrap();
    let live = capture.window(0., 1.).unwrap();
    let reference = lc_asr_dsp::to_16k(&wave, 48000);
    assert_eq!(archived.len(), reference.len());
    assert_eq!(live.samples().len(), reference.len());
    for (i, &sample) in reference.iter().enumerate() {
        assert!((sample - live.samples()[i]).abs() < 1e-6, "live at {i}");
        assert!((sample - archived[i]).abs() < 0.00005, "archive at {i}");
    }
    capture.close().unwrap();
}

#[test]
fn batches_at_48k_follow_samples_across_10ms_delivery_boundaries() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::new(vec![device(System, 48000, 1)]);
    let capture = active_system(&host);
    for block in 1..=15 {
        let packets = (block * 1024 + 479) / 480;
        host.time(100. + packets as f64 * 0.01);
        host.latest(System).pcm(&[0.4; 1024], 0);
    }
    capture.stop().unwrap();
    let audio = capture.window(0., 0.32).unwrap();
    assert_eq!(audio.samples().len(), 5120);
    for (i, &v) in audio.samples().iter().enumerate() {
        assert!((0.2..0.55).contains(&v), "sample {i} = {v}");
    }
}

#[test]
fn test_switch_preserves_timeline_pcm_gain_and_single_owner() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    host.time(100.1);
    host.latest(System).emit(0.8, 0.1);
    assert_window(&capture, 0.0, 0.1, 0.8);
    assert_eq!(host.count("open", Microphone), 0);
    assert_eq!(switch(&capture, "both"), "both");
    assert_eq!(host.count("stop", System), 0);
    host.time(100.2);
    host.latest(System).emit(0.8, 0.1);
    host.latest(Microphone).emit(0.4, 0.1);
    assert_window(&capture, 0.11, 0.19, 0.6);
    assert_eq!(switch(&capture, "microphone"), "microphone");
    assert_eq!(host.count("close", System), 1);
    host.time(100.3);
    host.latest(Microphone).emit(0.4, 0.1);
    host.latest(System).emit(1.0, 0.1);
    assert_window(&capture, 0.21, 0.29, 0.4);
    for source in ["system", "both", "microphone", "system"] {
        assert_eq!(switch(&capture, source), source);
    }
    assert_eq!(capture.status().duration_seconds, 0.3);
    assert_window(&capture, 0.0, 0.1, 0.8);
    capture.stop().unwrap();
    let operations = host.operations();
    let owner = operations[0].2;
    assert_ne!(owner, thread::current().id());
    assert!(operations.iter().all(|entry| entry.2 == owner));
    assert_eq!(operations.last().unwrap().0, "terminate");
    host.assert_all_inputs_closed_once();
    assert_eq!(
        capture.set_source("both").unwrap_err().message,
        "当前没有正在采集的音频"
    );
}

#[test]
fn test_failed_new_input_keeps_existing_capture_and_allows_retry() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    host.fail_start(Some(Microphone));
    let failure = capture
        .set_source("both")
        .unwrap()
        .wait_timeout(WAIT)
        .unwrap()
        .unwrap_err();
    assert_eq!(failure.message, "切换音源失败：device denied");
    assert_eq!(capture.status().source.as_deref(), Some("system"));
    assert_eq!(host.count("close", Microphone), 1);
    assert_eq!(host.count("close", System), 0);
    host.fail_start(None);
    assert_eq!(switch(&capture, "both"), "both");
    capture.stop().unwrap();
}

#[test]
fn test_stop_while_device_opens_settles_every_request() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let (entered, release) = host.gate("start", Microphone);
    let first = capture.set_source("both").unwrap();
    entered.recv_timeout(WAIT).unwrap();
    let second = capture.set_source("microphone").unwrap();
    capture.request_stop();
    release.send(()).unwrap();
    capture.stop().unwrap();
    assert_eq!(
        first.wait_timeout(WAIT).unwrap().unwrap_err().message,
        "切换音源失败：录音正在结束"
    );
    assert_eq!(
        second.wait_timeout(WAIT).unwrap().unwrap_err().message,
        "录音已结束"
    );
    assert_eq!(capture.status().source.as_deref(), Some("system"));
    assert_eq!(host.count("close", Microphone), 1);
    assert_eq!(host.count("close", System), 1);
}

#[test]
fn stop_during_switch_keeps_queued_pcm_and_tail_without_extending_archive() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let dir = TempDir::new();
    let writer = Arc::new(Writer::default());
    let capture = host.recording(
        "system",
        RecordingOptions {
            backlog: Some(Arc::new(RecordingBacklog::new(
                Arc::new(PcmSpool::new(Some(dir.path().to_owned()))),
                writer.clone(),
            ))),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    let input = host.latest(System);
    let (entered, release) = host.gate("start", Microphone);
    let change = capture.set_source("both").unwrap();
    entered.recv_timeout(WAIT).unwrap();
    let end = (1024.0 + 127.0) / 16000.0;
    host.time(100.0 + end);
    capture.request_stop();
    // The input clock was sampled before the owner acquired the stop lock.
    let mut control = None;
    host.emit_at(100.064, || control = Some(input.pcm(&[0.2; 1024], 0)));
    host.time(101.0);
    if control == Some(CallbackControl::Continue) {
        input.pcm(&[0.7; 127], lc_capture::INPUT_TAIL);
    }
    release.send(()).unwrap();
    capture.stop().unwrap();
    assert!(change.wait_timeout(WAIT).unwrap().is_err());
    assert_eq!(control, Some(CallbackControl::Continue));
    assert_eq!(capture.status().duration_seconds, end);
    assert_eq!(writer.bytes.lock().len(), (1024 + 127) * 2);
    assert_window(&capture, 0.0, 0.064, 0.2);
    assert_window(&capture, 0.064, end, 0.7);
    assert!(capture.warnings().is_empty());
    capture.close().unwrap();
}

#[test]
fn retiring_input_keeps_only_the_pre_switch_prefix_of_a_full_packet() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let input = host.latest(System);
    let (entered, release) = host.gate("stop", System);
    host.time(100.040);
    let change = capture.set_source("microphone").unwrap();
    entered.recv_timeout(WAIT).unwrap();
    host.time(100.064);
    let control = input.pcm(&[0.8; 1024], 0);
    host.latest(Microphone).pcm(&[0.4; 384], 0);
    release.send(()).unwrap();
    assert_eq!(change.wait_timeout(WAIT).unwrap().unwrap(), "microphone");
    capture.stop().unwrap();
    assert_eq!(control, CallbackControl::Stop);
    assert_window(&capture, 0.0, 0.040, 0.8);
    assert_window(&capture, 0.040, 0.064, 0.4);
    assert!(capture.warnings().is_empty());
    capture.close().unwrap();
}

#[test]
fn test_stop_signal_freezes_duration_and_rejects_late_callbacks() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    host.time(100.1);
    host.latest(System).emit(0.8, 0.1);
    capture.request_stop();
    host.time(110.0);
    assert_eq!(host.latest(System).emit(1.0, 0.1), CallbackControl::Stop);
    capture.request_stop();
    capture.stop().unwrap();
    assert_eq!(capture.status().duration_seconds, 0.1);
    assert_eq!(capture.status().buffered_blocks, 1);
    assert_eq!(host.count("close", System), 1);
}

#[test]
fn test_stopped_recording_releases_ownership_but_stays_readable_until_close() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    host.time(100.1);
    host.latest(System).emit(0.8, 0.1);
    capture.stop().unwrap();
    assert_window(&capture, 0.0, 0.1, 0.8);
    let fresh = active_system(&host);
    fresh.stop().unwrap();
    capture.close().unwrap();
    capture.close().unwrap();
    assert_eq!(capture.status().buffered_blocks, 0);
}

#[test]
fn test_close_keeps_buffers_and_ownership_until_device_teardown_finishes() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    host.time(100.1);
    host.latest(System).emit(0.8, 0.1);
    capture.close().unwrap();
    assert_eq!(capture.status().buffered_blocks, 1);
    let (entered, release) = host.gate("close", System);
    capture.request_stop();
    entered.recv_timeout(WAIT).unwrap();
    let fresh = host.recording("system", RecordingOptions::default());
    assert_eq!(fresh.start().unwrap_err().code, "capture_busy");
    assert_eq!(capture.status().buffered_blocks, 1);
    release.send(()).unwrap();
    capture.stop().unwrap();
    assert_eq!(capture.status().buffered_blocks, 0);
}

#[test]
fn test_new_recording_waits_for_unfinished_device_teardown() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let (entered, release) = host.gate("stop", System);
    capture.request_stop();
    entered.recv_timeout(WAIT).unwrap();
    let fresh = host.recording("system", RecordingOptions::default());
    assert_eq!(fresh.start().unwrap_err().code, "capture_busy");
    assert_eq!(host.count("open", System), 1);
    release.send(()).unwrap();
    capture.stop().unwrap();
    fresh.start().unwrap();
    fresh.stop().unwrap();
}

#[test]
fn test_stop_before_start_never_opens_devices() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = host.recording("both", RecordingOptions::default());
    capture.request_stop();
    capture.start().unwrap();
    capture.stop().unwrap();
    assert!(host.operations().is_empty());
}

#[test]
fn test_stop_during_input_open_does_not_start_new_input() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let (entered, release) = host.gate("open", Microphone);
    let request = capture.set_source("both").unwrap();
    entered.recv_timeout(WAIT).unwrap();
    capture.request_stop();
    release.send(()).unwrap();
    capture.stop().unwrap();
    assert!(
        request
            .wait_timeout(WAIT)
            .unwrap()
            .unwrap_err()
            .message
            .contains("结束")
    );
    assert_eq!(host.count("start", Microphone), 0);
    assert_eq!(host.count("close", Microphone), 1);
}

#[test]
fn test_new_callback_does_not_rewrite_before_switch_and_disabled_buffers_expire() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = host.recording(
        "system",
        RecordingOptions {
            buffer_seconds: 2.0,
            ..Default::default()
        },
    );
    capture.start().unwrap();
    host.time(100.1);
    host.latest(System).emit(0.8, 0.1);
    host.time(100.15);
    switch(&capture, "microphone");
    host.time(100.2);
    host.latest(Microphone).emit(0.4, 0.2);
    assert_window(&capture, 0.0, 0.1, 0.8);
    assert_window(&capture, 0.1, 0.14, 0.0);
    assert_window(&capture, 0.16, 0.19, 0.4);
    host.time(104.0);
    host.latest(Microphone).emit(0.4, 0.1);
    assert_eq!(capture.status().buffered_blocks, 1);
    capture.stop().unwrap();
}

#[test]
fn test_backlog_spool_serves_audio_older_than_the_buffer_until_closed() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let dir = TempDir::new();
    let spool = Arc::new(PcmSpool::new(Some(dir.path().into())));
    let capture = host.recording(
        "system",
        RecordingOptions {
            buffer_seconds: 3.0,
            backlog: Some(spool.clone()),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    for second in 1..=5 {
        let time = 100.0 + f64::from(second);
        host.emit_at(time, || {
            host.latest(System).emit(second as f32 / 10.0, 1.0);
        });
        wait_until(|| spool.duration() >= f64::from(second) - 0.25);
    }
    assert!(!capture.status().saved_audio);
    assert_pcm(capture.window(0.0, 1.0).unwrap().samples(), 0.1, 1e-4);
    capture.stop().unwrap();
    assert_pcm(capture.window(1.0, 2.0).unwrap().samples(), 0.2, 1e-4);
    assert_pcm(capture.window(4.0, 5.0).unwrap().samples(), 0.5, 1e-4);
    capture.close().unwrap();
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    assert_eq!(
        capture.window(0.0, 1.0).unwrap_err().code,
        "capture_backlog"
    );
}

#[test]
fn test_invalid_or_missing_source_does_not_replace_selected_input() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = host.recording(
        "system",
        RecordingOptions {
            microphone_id: Some("missing-mic".into()),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    assert_eq!(
        capture.set_source("unknown").unwrap_err().message,
        "音源必须为 system、microphone 或 both"
    );
    let error = capture
        .set_source("microphone")
        .unwrap()
        .wait_timeout(WAIT)
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.message,
        "切换音源失败：找不到所选的麦克风设备，请检查设备连接和选择。"
    );
    assert_eq!(capture.status().source.as_deref(), Some("system"));
    assert_eq!(capture.status().state, CaptureState::Recording);
    assert_eq!(switch(&capture, "system"), "system");
    assert_eq!(host.count("open", System), 1);
    capture.stop().unwrap();
}

#[test]
fn test_active_mix_counts_sources_at_each_sample_including_silent_source() {
    let block = |start, value| CapturedBlock::new(start, 16000, vec![value; 1600]);
    let tracks = [
        vec![block(0.0, 0.8), block(0.1, 0.8)],
        vec![block(0.1, 0.0)],
    ];
    let got = mix_samples(&tracks, 0.2, 0.0, true);
    assert_pcm(&got[..1600], 0.8, 0.0);
    assert_pcm(&got[1600..], 0.4, 0.0);
    let tracks = [
        vec![block(0.0, 0.4), block(0.0, 0.4)],
        vec![block(0.0, 0.0)],
    ];
    assert_pcm(&mix_samples(&tracks, 0.1, 0.0, true), 0.4, 0.0);
    assert_pcm(&mix_samples(&tracks, 0.1, 0.0, false), 0.4, 0.0);
}

#[test]
fn test_recording_tee_receives_same_mixed_timeline_across_source_switch() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let writer = Arc::new(Writer::default());
    let dir = TempDir::new();
    let spool = Arc::new(PcmSpool::new(Some(dir.path().into())));
    let tee = Arc::new(RecordingBacklog::new(spool.clone(), writer.clone()));
    let capture = host.recording(
        "system",
        RecordingOptions {
            backlog: Some(tee),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    host.time(100.1);
    host.latest(System).emit(0.8, 0.1);
    switch(&capture, "both");
    host.time(100.2);
    host.latest(System).emit(0.8, 0.1);
    host.latest(Microphone).emit(0.4, 0.1);
    switch(&capture, "microphone");
    host.time(100.3);
    host.latest(Microphone).emit(0.4, 0.1);
    capture.stop().unwrap();
    let saved: Vec<_> = writer
        .bytes
        .lock()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32768.0)
        .collect();
    assert_eq!(saved, spool.samples(0.0, 0.3).unwrap());
    assert_pcm(&saved[..1600], 0.8, 1e-4);
    assert_pcm(&saved[1600..3200], 0.6, 1e-4);
    assert_pcm(&saved[3200..], 0.4, 1e-4);
    capture.close().unwrap();
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn cancelled_source_change_does_not_open_inputs() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let (entered, release) = host.gate("open", Microphone);
    let first = capture.set_source("both").unwrap();
    entered.recv_timeout(WAIT).unwrap();
    assert!(!first.cancel());
    let cancelled = capture.set_source("microphone").unwrap();
    assert!(cancelled.cancel());
    assert_eq!(
        cancelled.wait_timeout(WAIT).unwrap().unwrap_err().code,
        "cancelled"
    );
    release.send(()).unwrap();
    assert_eq!(first.wait_timeout(WAIT).unwrap().unwrap(), "both");
    assert_eq!(switch(&capture, "both"), "both");
    assert_eq!(capture.status().source.as_deref(), Some("both"));
    assert_eq!(host.count("stop", System), 0);
    capture.stop().unwrap();
}

#[test]
fn input_invalidation_is_reported_and_releases_ownership() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    assert_eq!(
        host.latest(System).fail("endpoint invalidated"),
        CallbackControl::Stop
    );
    let error = capture.stop().err().unwrap();
    assert_eq!(error.code, "capture_failed");
    assert_eq!(error.message, "录音失败：endpoint invalidated");
    assert_eq!(capture.status().state, CaptureState::Error);
    let fresh = active_system(&host);
    fresh.stop().unwrap();
}

#[test]
fn archive_takes_precedence_and_survives_capture_close() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let spool = Arc::new(PcmSpool::default());
    let archive = Arc::new(PcmSpool::default());
    let capture = host.recording(
        "system",
        RecordingOptions {
            archive: Some(archive.clone()),
            backlog: Some(spool.clone()),
            limit_seconds: Some(0.1),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    host.emit_at(100.2, || {
        host.latest(System).emit(0.8, 0.2);
    });
    wait_until(|| capture.status().state == CaptureState::Stopped);
    assert!(capture.status().saved_audio);
    assert_eq!(capture.status().duration_seconds, 0.1);
    assert_eq!(archive.duration(), 0.1);
    assert_eq!(spool.duration(), 0.0);
    capture.close().unwrap();
    assert_pcm(&archive.samples(0.0, 0.1).unwrap(), 0.8, 1e-4);
}

#[test]
fn heartbeat_expiration_and_persist_overrun_are_reported() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let idle = host.recording(
        "system",
        RecordingOptions {
            idle_seconds: 0.25,
            ..Default::default()
        },
    );
    idle.start().unwrap();
    host.time(100.1);
    idle.heartbeat();
    host.time(100.3);
    assert_eq!(idle.status().state, CaptureState::Recording);
    host.time(100.5);
    wait_until(|| idle.status().state == CaptureState::Stopped);
    assert_eq!(
        idle.warnings(),
        ["识别长时间未响应，录音已自动停止，请核对末尾内容。"]
    );

    let capture = host.recording(
        "system",
        RecordingOptions {
            backlog: Some(Arc::new(PcmSpool::default())),
            buffer_seconds: 2.0,
            ..Default::default()
        },
    );
    capture.start().unwrap();
    host.time(103.0);
    wait_until(|| capture.status().state == CaptureState::Error);
    let error = capture.stop().err().unwrap();
    assert_eq!(error.code, "storage_failed");
    assert_eq!(
        error.message,
        "磁盘归档落后超出缓冲，已停止采集以避免静默丢失录音。"
    );
}

#[test]
fn recording_accepts_pcm_when_the_clock_starts_at_zero() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    host.time(0.0);
    let capture = active_system(&host);
    assert_eq!(capture.status().duration_seconds, 0.0);
    host.time(0.1);
    host.latest(System).emit(0.8, 0.1);
    capture.stop().unwrap();
    assert_eq!(capture.status().duration_seconds, 0.1);
    assert_window(&capture, 0.0, 0.1, 0.8);
}

#[test]
fn startup_callback_error_waits_for_teardown_before_allowing_a_retry() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    host.invalidate_on_start(Microphone);
    let (entered, release) = host.gate("close", Microphone);
    let capture = host.recording("both", RecordingOptions::default());
    thread::scope(|scope| {
        let (returned, result) = bounded(1);
        let capture = &capture;
        scope.spawn(move || returned.send(capture.start()).unwrap());
        entered.recv_timeout(WAIT).unwrap();
        let early = result.recv_timeout(Duration::from_millis(200));
        release.send(()).unwrap();
        let (error, waited) = match early {
            Ok(result) => (result.unwrap_err(), false),
            Err(_) => (result.recv_timeout(WAIT).unwrap().unwrap_err(), true),
        };
        assert_eq!(error.code, "capture_unavailable");
        assert_eq!(
            error.message,
            "录音启动失败：endpoint invalidated during start"
        );
        assert!(waited, "start returned before the input closed");
        assert_eq!(host.count("start", System), 0);
        assert_eq!(host.count("close", System), 1);
        assert_eq!(host.operations().last().unwrap().0, "terminate");
        active_system(&host).stop().unwrap();
    });
}

#[test]
fn invalidated_input_stop_failure_keeps_the_other_stop_and_final_recording() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    host.fail_stop(Microphone);
    let writer = Arc::new(Writer::default());
    let backlog = Arc::new(RecordingBacklog::new(
        Arc::new(PcmSpool::default()),
        writer.clone(),
    ));
    let capture = host.recording(
        "both",
        RecordingOptions {
            backlog: Some(backlog),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    host.time(100.1);
    host.latest(System).emit(0.5, 0.1);
    assert_eq!(
        host.latest(Microphone).fail("invalidated"),
        CallbackControl::Stop
    );
    let error = capture.stop().err().unwrap();
    assert_eq!(error.code, "capture_failed");
    assert_eq!(error.message, "录音失败：invalidated");
    let pcm = writer.bytes.lock();
    assert_eq!(pcm.len(), 1600 * 2);
    assert!(
        pcm.as_chunks::<2>()
            .0
            .iter()
            .all(|sample| i16::from_le_bytes(*sample) == 16383)
    );
    assert_eq!(*writer.finishes.lock(), 1);
    let operations = host.operations();
    let other_stop = operations
        .iter()
        .position(|(op, kind, _)| *op == "stop" && *kind == Some(System))
        .unwrap();
    let first_close = operations
        .iter()
        .position(|(op, _, _)| *op == "close")
        .unwrap();
    assert!(other_stop < first_close);
}

#[test]
fn input_drop_panic_still_terminates_host_finishes_sink_and_wakes_waiters() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    host.panic_on_drop(Microphone);
    let writer = Arc::new(Writer::default());
    let capture = host.recording(
        "both",
        RecordingOptions {
            backlog: Some(Arc::new(RecordingBacklog::new(
                Arc::new(PcmSpool::default()),
                writer.clone(),
            ))),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    let error = capture.stop().err().unwrap();
    assert_eq!(error.code, "capture_failed");
    assert!(error.message.contains("清理异常"));
    assert_eq!(*writer.finishes.lock(), 1);
    assert_eq!(host.count("close", Microphone), 1);
    assert_eq!(host.count("close", System), 1);
    assert_eq!(host.operations().last().unwrap().0, "terminate");
    active_system(&host).stop().unwrap();
}

#[test]
fn device_enumeration_terminates_the_host_after_success_and_error() {
    let expected = device(System, 48000, 2);
    for should_fail in [false, true] {
        let host = FakeHost::new(vec![expected.clone()]);
        if should_fail {
            host.fail_enumeration();
            let error = list_devices(&host).unwrap_err();
            assert_eq!(error.code, "capture_unavailable");
            assert_eq!(
                error.message,
                "无法枚举 WASAPI 音频设备：enumeration failed"
            );
        } else {
            assert_eq!(
                list_devices(&host).unwrap().as_slice(),
                std::slice::from_ref(&expected)
            );
        }
        let owner = thread::current().id();
        assert_eq!(
            host.operations(),
            [
                ("initialize", None, owner),
                ("devices", None, owner),
                ("terminate", None, owner),
            ]
        );
    }
}

#[test]
fn stop_preserves_partial_tail_at_sample_precision_and_reports_cache_failure() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let dir = TempDir::new();
    let writer = Arc::new(Writer::default());
    let tee = Arc::new(RecordingBacklog::new(
        Arc::new(PcmSpool::new(Some(dir.path().join("missing")))),
        writer.clone(),
    ));
    let capture = host.recording(
        "system",
        RecordingOptions {
            backlog: Some(tee),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    let input = host.latest(System);
    host.emit_at(100.1, || {
        input.pcm(&[0.2; 1600], 2);
    });
    host.emit_at(100.2, || {
        input.pcm(&[0.3; 1600], 2);
    });
    let (entered, release) = host.gate("stop", System);
    host.time(100.2 + 127.0 / 16000.0);
    capture.request_stop();
    entered.recv_timeout(WAIT).unwrap();
    // Simulate SessionRunner cleanup after a stop timeout, before final persist.
    capture.close().unwrap();
    assert_eq!(*writer.finishes.lock(), 0);
    host.time(101.0);
    input.pcm(&[0.7; 127], lc_capture::INPUT_TAIL);
    release.send(()).unwrap();
    capture.stop().unwrap();
    assert_eq!(capture.status().duration_seconds, 3327.0 / 16000.0);
    let bytes = writer.bytes.lock();
    assert_eq!(bytes.len(), 3327 * 2);
    assert!(*writer.finishes.lock() > 0);
    assert!(
        bytes[6400..]
            .chunks_exact(2)
            .all(|s| i16::from_le_bytes([s[0], s[1]]) == (0.7 * 32767.0) as i16)
    );
    let warnings = capture.warnings();
    assert_eq!(warnings.len(), 2);
    assert!(warnings[0].contains("不连续"));
    assert_eq!(capture.continuity()[1].unknown, 2);
    assert!(warnings[1].contains("缓存读写失败"));
    capture.close().unwrap();
}

#[test]
fn switch_clips_only_the_overlapping_tail_and_warns_once() {
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let input = host.latest(System);
    host.time(100.1);
    input.emit(0.2, 0.1);
    let (entered, release) = host.gate("stop", System);
    host.time(100.105);
    let change = capture.set_source("microphone").unwrap();
    entered.recv_timeout(WAIT).unwrap();
    host.time(100.205);
    input.pcm(&[0.7; 127], lc_capture::INPUT_TAIL);
    host.latest(Microphone).emit(0.4, 0.1);
    release.send(()).unwrap();
    assert_eq!(change.wait_timeout(WAIT).unwrap().unwrap(), "microphone");
    capture.stop().unwrap();
    assert_window(&capture, 0.0, 0.1, 0.2);
    assert_window(&capture, 0.1, 0.105, 0.7);
    assert_window(&capture, 0.105, 0.205, 0.4);
    assert_eq!(capture.warnings().len(), 1);
    assert!(capture.warnings()[0].contains("尾帧"));
    capture.close().unwrap();
}

#[test]
fn backlog_keeps_unread_audio_at_89_and_91_seconds_and_releases_after_consume() {
    use lc_capture::Capture;
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let dir = TempDir::new();
    let spool = Arc::new(PcmSpool::new(Some(dir.path().into())));
    let capture = host.recording(
        "system",
        RecordingOptions {
            backlog: Some(spool.clone()),
            ..Default::default()
        },
    );
    capture.start().unwrap();
    for second in [1, 30, 60, 89, 91] {
        host.emit_at(100.0 + f64::from(second), || {
            host.latest(System).emit(0.5, 1.0);
        });
        capture.heartbeat();
        wait_until(|| spool.duration() >= f64::from(second) - 0.3);
        if second >= 89 {
            assert_pcm(capture.window(0.0, 1.0).unwrap().samples(), 0.5, 1e-4);
        }
    }
    capture.stop().unwrap();
    capture.consumed_through(64.9);
    assert_eq!(dir.path().read_dir().unwrap().count(), 2);
    capture.consumed_through(65.0);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    assert_pcm(&spool.samples(90.0, 91.0).unwrap(), 0.5, 1e-4);
    capture.close().unwrap();
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn discontinuities_count_per_input_across_switches_without_mutating_pcm() {
    use lc_capture::ContinuityEvent::*;
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::new(vec![device(Microphone, 16000, 1), device(System, 48000, 2)]);
    let capture = active_system(&host);
    let system = host.latest(System);
    system.continuity(StartDiscontinuity);
    assert!(capture.warnings().is_empty());
    let gap = Anomaly {
        missing_frames: Some(48),
        timestamp_error: false,
    };
    system.continuity(gap);
    system.continuity(gap);
    assert_eq!(capture.continuity()[1].missing_frames, 96);
    assert_eq!(capture.continuity()[1].missing_seconds, 0.002);
    assert_eq!(capture.warnings().len(), 1);
    assert!(capture.warnings()[0].contains("2 次"));
    host.time(100.1);
    system.emit(0.3, 0.1);
    assert_eq!(switch(&capture, "both"), "both");
    let microphone = host.latest(Microphone);
    microphone.continuity(StartDiscontinuity);
    microphone.continuity(Anomaly {
        missing_frames: None,
        timestamp_error: true,
    });
    microphone.continuity(Anomaly {
        missing_frames: None,
        timestamp_error: false,
    });
    system.continuity(gap);
    host.time(100.2);
    system.emit(0.3, 0.1);
    microphone.emit(0.2, 0.1);
    assert_eq!(switch(&capture, "microphone"), "microphone");
    system.continuity(gap); // retired route
    assert_eq!(switch(&capture, "both"), "both");
    host.latest(System).continuity(StartDiscontinuity);
    capture.stop().unwrap();
    let [mic, sys] = capture.continuity();
    assert_eq!(
        (mic.starts, mic.anomalies, mic.timestamp_errors, mic.unknown),
        (1, 2, 1, 2)
    );
    assert_eq!((sys.starts, sys.anomalies, sys.missing_frames), (2, 3, 144));
    assert!(capture.warnings()[1].contains("3.00 毫秒"));
    assert_eq!(capture.warnings().len(), 2);
    let audio = capture.window(0., 0.2).unwrap();
    assert_eq!(audio.samples().len(), 3200);
    assert!((audio.samples()[800] - 0.3).abs() < 0.002);
    assert!((audio.samples()[2400] - 0.25).abs() < 0.002);
    capture.close().unwrap();
}

#[test]
fn switch_reports_early_packets_only_for_the_input_that_actually_started() {
    use lc_capture::ContinuityEvent::*;
    let _serial = RECORDING_TEST.lock();
    let host = FakeHost::default();
    let capture = active_system(&host);
    let gap = Anomaly {
        missing_frames: Some(16),
        timestamp_error: false,
    };
    let mut attempts = Vec::new();
    for deny in [true, false] {
        host.fail_start(deny.then_some(Microphone));
        let (entered, release) = host.gate("start", Microphone);
        let switched = capture.set_source("both").unwrap();
        entered.recv_timeout(WAIT).unwrap();
        let stream = host.latest(Microphone);
        stream.continuity(StartDiscontinuity);
        stream.continuity(gap);
        stream.pcm(&[0.2; 128], 2);
        attempts.push((stream, capture.continuity()[0]));
        release.send(()).unwrap();
        assert_eq!(switched.wait_timeout(WAIT).unwrap().is_err(), deny);
    }
    let accepted = capture.continuity()[0];
    assert_eq!(switch(&capture, "system"), "system");
    for (input, _) in &attempts {
        input.pcm(&[0.2; 128], 2);
        input.continuity(gap);
    }
    capture.stop().unwrap();
    assert_eq!(attempts[0].1, Default::default());
    assert_eq!(attempts[1].1, Default::default());
    assert_eq!(
        (
            accepted.starts,
            accepted.anomalies,
            accepted.unknown,
            accepted.missing_frames
        ),
        (1, 2, 1, 16)
    );
    assert_eq!(capture.continuity()[0], accepted);
    assert_eq!(capture.continuity()[1], Default::default());
    capture.close().unwrap();
}
