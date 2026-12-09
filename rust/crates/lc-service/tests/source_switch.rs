mod e1_support;
mod support;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use e1_support::*;
use lc_asr_core::AsrError;
use lc_capture::{
    AudioHost, AudioInput, Clock, Device, InputCallback, InputEvent, PcmSpool, Recording,
    RecordingOptions,
};
use lc_service::ServiceFacade;
use parking_lot::Mutex;
use support::Scratch;

#[test]
fn test_meeting_switch_keeps_store_stream_and_emits_confirmed_state() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let _owner = FAKE_WASAPI_OWNER.lock();
    let host = Arc::new(Host::default());
    *runtime.capture_factory.lock() = Some(Arc::new({
        let host = host.clone();
        move |_| {
            Ok(Arc::new(Recording::new(
                host.clone(),
                Arc::new(FakeClock),
                "system",
                RecordingOptions::default(),
            )?))
        }
    }));
    let (service, events) = service(root.path(), runtime.clone());
    service.configure_schedule(5, false).unwrap();
    let id = service.start(request("meeting")).unwrap().session_id;
    recording(&service);
    let meeting_id = service.snapshot().unwrap().meeting.unwrap().metadata.id;
    let mut previous = "system";
    for source in ["microphone", "system", "both"] {
        let (gate, open) = Gate::setup();
        *host.switch_gate.lock() = Some(gate);
        let pending = service.set_source(source, Some(&id)).unwrap();
        open.entered();
        assert_eq!(pending.source, previous);
        assert_eq!(pending.requested_source.as_deref(), Some(source));
        assert!(pending.switching);
        assert_eq!(service.snapshot().unwrap().audio_source, pending);
        assert_eq!(
            service.set_source(previous, Some(&id)).unwrap_err().message,
            "正在切换音源，请等待完成"
        );
        open.release();
        until(|| !service.snapshot().unwrap().audio_source.switching);
        let snapshot = service.snapshot().unwrap();
        assert_eq!(snapshot.audio_source.source, source);
        assert!(snapshot.audio_source.requested_source.is_none());
        assert_eq!(snapshot.meeting.unwrap().metadata.id, meeting_id);
        previous = source;
    }
    assert_eq!(runtime.preparations.load(SeqCst), 1);
    end(&service, false);
    assert_eq!(
        service.snapshot().unwrap().meeting.unwrap().metadata.status,
        "ended"
    );
    let changes = after_join(&events, "session.source");
    assert_eq!(changes.len(), 7);
    assert!(
        changes
            .iter()
            .all(|event| event.session_id.as_deref() == Some(&id))
    );
    for (pair, source) in
        changes[1..]
            .as_chunks::<2>()
            .0
            .iter()
            .zip(["microphone", "system", "both"])
    {
        assert_eq!(pair[0].payload["switching"], true);
        assert_eq!(pair[0].payload["requested_source"], source);
        assert!(pair[0].payload.get("error").is_none());
        assert_eq!(pair[1].payload["source"], source);
        assert_eq!(pair[1].payload["switching"], false);
        assert_eq!(pair[1].payload["error"], "");
    }
}

#[test]
fn test_switch_failure_rolls_back_without_ending_meeting_and_can_retry() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, events) = service(root.path(), runtime.clone());
    let mut profile = service.configuration().unwrap().api_profiles.remove(0);
    profile.model = Some("fixture".into());
    profile.api_key = Some("fixture-source-secret".into());
    service
        .set_api_profiles(vec![profile.clone()], &profile.id)
        .unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    *runtime.switch_failure.lock() = Some(AsrError::new(
        "capture_source_failed",
        "设备不可用 fixture-source-secret",
    ));
    assert_eq!(service.set_source("both", None).unwrap().source, "system");
    assert!(service.snapshot().unwrap().active);
    assert_eq!(
        after_join(&events, "session.source")
            .last()
            .unwrap()
            .payload["error"],
        "设备不可用 [redacted]"
    );
    assert_eq!(
        service.set_source("microphone", None).unwrap().source,
        "microphone"
    );
    end(&service, false);
    assert_eq!(
        service.snapshot().unwrap().meeting.unwrap().entries[0].text,
        TRANSCRIPT
    );
}

static FAKE_WASAPI_OWNER: Mutex<()> = Mutex::new(());

struct FakeClock;
impl Clock for FakeClock {
    fn now(&self) -> f64 {
        0.0
    }
}

#[derive(Default)]
struct Host {
    microphone_gate: Mutex<Option<Gate>>,
    switch_gate: Mutex<Option<Gate>>,
    system_callback: Mutex<Option<InputCallback>>,
    opens: AtomicUsize,
}

struct Input;
impl AudioInput for Input {
    fn start(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AudioHost for Host {
    fn devices(&self) -> io::Result<Vec<Device>> {
        Ok(test_devices())
    }
    fn open_input(
        &self,
        device: &Device,
        _channels: u16,
        _rate: u32,
        _frames: usize,
        callback: InputCallback,
    ) -> io::Result<Box<dyn AudioInput>> {
        self.opens.fetch_add(1, SeqCst);
        let gate = self.switch_gate.lock().take();
        if let Some(gate) = gate {
            gate.block();
        }
        if device.id == "microphone-default" {
            let gate = self.microphone_gate.lock().take();
            if let Some(gate) = gate {
                gate.block();
            }
        } else {
            *self.system_callback.lock() = Some(callback);
        }
        Ok(Box::new(Input))
    }
}

#[test]
fn test_switch_guards_and_stop_with_pending_change() {
    let _owner = FAKE_WASAPI_OWNER.lock();
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let host = Arc::new(Host::default());
    let (gate, open) = Gate::setup();
    *host.microphone_gate.lock() = Some(gate);
    *runtime.capture_factory.lock() = Some(Arc::new({
        let host = host.clone();
        move |_| {
            Ok(Arc::new(Recording::new(
                host.clone(),
                Arc::new(FakeClock),
                "system",
                RecordingOptions {
                    backlog: Some(Arc::new(PcmSpool::default())),
                    ..RecordingOptions::default()
                },
            )?))
        }
    }));
    let (service, events) = service(root.path(), runtime);
    service.configure_schedule(5, false).unwrap();
    assert_eq!(
        service.set_source("both", None).unwrap_err().message,
        "只能在会议录音过程中切换音源"
    );
    let id = service.start(request("meeting")).unwrap().session_id;
    recording(&service);
    assert_eq!(
        service
            .set_source("both", Some("older"))
            .unwrap_err()
            .message,
        "会议已切换，请重新选择音源"
    );
    assert_eq!(
        service.set_source("invalid", None).unwrap_err().message,
        "不支持的音源"
    );
    let pending = service.set_source("both", Some(&id)).unwrap();
    open.entered();
    assert_eq!(pending.source, "system");
    assert_eq!(pending.requested_source.as_deref(), Some("both"));
    assert_eq!(
        service.set_source("microphone", None).unwrap_err().message,
        "正在切换音源，请等待完成"
    );
    service.stop(false).unwrap();
    assert_eq!(
        service.set_source("microphone", None).unwrap_err().message,
        "只能在会议录音过程中切换音源"
    );
    open.release();
    assert!(service.wait(LIMIT));
    assert!(!service.snapshot().unwrap().audio_source.switching);
    let changes = after_join(&events, "session.source");
    assert_eq!(changes.len(), 3);
    assert!(changes.last().unwrap().payload.get("error").is_some());
    assert_eq!(host.opens.load(SeqCst), 2);
}

#[test]
fn test_captions_do_not_accept_meeting_source_command() {
    let root = Scratch::new();
    let (service, _) = service(root.path(), Arc::default());
    service.start(request("captions")).unwrap();
    recording(&service);
    assert_eq!(
        service.set_source("microphone", None).unwrap_err().message,
        "只能在会议录音过程中切换音源"
    );
}

#[test]
fn explicit_missing_device_never_falls_back_and_becomes_session_error() {
    let _owner = FAKE_WASAPI_OWNER.lock();
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let host = Arc::new(Host::default());
    *runtime.capture_factory.lock() = Some(Arc::new({
        let host = host.clone();
        move |_| {
            Ok(Arc::new(Recording::new(
                host.clone(),
                Arc::new(FakeClock),
                "system",
                RecordingOptions {
                    system_id: Some("legacy-index-0".into()),
                    ..RecordingOptions::default()
                },
            )?))
        }
    }));
    let (service, events) = service(root.path(), runtime);
    service.configure_schedule(5, false).unwrap();
    let devices = service.devices().unwrap();
    assert_eq!(devices[0].id, "speaker-default");
    assert_eq!(devices[0].kind, "system");
    assert_eq!(devices[0].channels, 2);
    assert_eq!(devices[0].sample_rate, 48_000);
    service.start(request("meeting")).unwrap();
    assert!(service.wait(LIMIT));
    assert_eq!(service.snapshot().unwrap().state, "error");
    let errors = after_join(&events, "error");
    assert_eq!(
        errors[0].payload,
        "录音失败：找不到所选的系统声音设备，请检查设备连接和选择。"
    );
    assert_eq!(host.opens.load(SeqCst), 0);
}

#[test]
fn progress_from_previous_session_is_discarded() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (service, events) = service(root.path(), runtime.clone());
    let old_id = service.start(request("captions")).unwrap().session_id;
    recording(&service);
    end(&service, false);
    let new_id = service.start(request("captions")).unwrap().session_id;
    recording(&service);
    let old_observer = runtime.observers.lock()[0].clone();
    old_observer(startup_event("startup_total"));
    let snapshot = service.snapshot().unwrap();
    let events: Vec<_> = events.try_iter().collect();
    let boundary = events
        .iter()
        .position(|event| event.session_id.as_deref() == Some(&new_id))
        .unwrap();
    assert!(
        events[boundary..]
            .iter()
            .all(|event| event.session_id.as_deref() != Some(&old_id))
    );
    assert_eq!(snapshot.sequence, events.last().unwrap().sequence);
}

#[test]
fn invalidated_device_reaches_error_and_finished_events() {
    let _owner = FAKE_WASAPI_OWNER.lock();
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let host = Arc::new(Host::default());
    *runtime.capture_factory.lock() = Some(Arc::new({
        let host = host.clone();
        move |_| {
            Ok(Arc::new(Recording::new(
                host.clone(),
                Arc::new(FakeClock),
                "system",
                RecordingOptions::default(),
            )?))
        }
    }));
    let (service, events) = service(root.path(), runtime);
    service.configure_schedule(5, false).unwrap();
    let id = service.start(request("meeting")).unwrap().session_id;
    recording(&service);
    let callback = host.system_callback.lock().clone().unwrap();
    callback(InputEvent::Error(io::Error::other("系统声音设备已失效")));
    assert!(service.wait(LIMIT));
    let events: Vec<_> = events.try_iter().collect();
    let (index, error) = events
        .iter()
        .enumerate()
        .find(|(_, event)| event.name == "error")
        .unwrap();
    assert_eq!(error.session_id.as_deref(), Some(id.as_str()));
    assert_eq!(error.payload, "录音失败：系统声音设备已失效");
    assert_eq!(events.last().unwrap().name, "finished");
    assert_eq!(events[events.len() - 2].payload["state"], "error");
    assert!(index < events.len() - 2);
}
