mod e1_support;
mod support;

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use e1_support::*;
use lc_meetings::recordings::MeetingRecording;
use lc_service::{MeetingSettings, ServiceFacade};
use support::Scratch;

fn add_recording(root: &Path) -> PathBuf {
    let path = historical_meeting(root, "测试录音");
    let recording = MeetingRecording::new(
        &path,
        Arc::new(|_| panic!("recording fixture write failed")),
        None,
    );
    recording.append_pcm(&vec![0; 32_000]);
    recording.finish();
    fs::canonicalize(path).unwrap()
}

fn chronological_recordings(root: &Path) -> (PathBuf, PathBuf) {
    let first = add_recording(root);
    // Ensure distinct started_at values even with a coarse Windows wall clock.
    std::thread::sleep(Duration::from_millis(20));
    (first, add_recording(root))
}

#[test]
fn test_defaults_legacy_and_settings_validation() {
    let root = Scratch::new();
    let (service, _) = service(root.path(), Arc::default());
    let config = service.configuration().unwrap();
    assert_eq!(config.recording_retention, "none");
    assert_eq!(config.recording_retention_count, 10);
    assert_eq!(config.recording_bytes_per_hour, 230_400_044);
    assert_eq!(config.recording_kbps, 0);
    assert!(
        service
            .configure_recording_quality("none", 10, None, Some(18))
            .is_err()
    );
    for (k, bytes) in [
        (16, 14_400_000),
        (24, 21_600_000),
        (32, 28_800_000),
        (64, 57_600_000),
        (0, 230_400_044),
    ] {
        let saved = service
            .configure_recording_quality("none", 10, None, Some(k))
            .unwrap();
        assert_eq!(saved.recording_kbps, k);
        assert_eq!(saved.recording_bytes_per_hour, bytes);
        assert_eq!(
            MeetingSettings::load(&root.path().join("data/meeting-settings.json"))
                .unwrap()
                .recording_kbps,
            k
        );
    }
    for count in [1, 999] {
        service
            .configure_recording_retention("recent", count, None)
            .unwrap();
        let path = root.path().join("data/meeting-settings.json");
        assert_eq!(
            MeetingSettings::load(&path)
                .unwrap()
                .recording_retention_count,
            count
        );
    }
    for count in [0, 1000] {
        assert_eq!(
            service
                .configure_recording_retention("all", count, None)
                .err()
                .unwrap()
                .message,
            "录音保留数量须为 1–999 的整数"
        );
    }
}

#[test]
fn test_preview_confirmation_stale_plan_and_cancel_do_not_save() {
    let root = Scratch::new();
    let (older, newer) = chronological_recordings(root.path());
    let (service, _) = service(root.path(), Arc::default());
    service
        .configure_recording_retention("all", 10, None)
        .unwrap();
    let preview = service.preview_recording_retention("recent", 1).unwrap();
    assert_eq!(preview.deletion_count, 1);
    assert_eq!(preview.total_bytes, 32_044);
    assert_eq!(service.configuration().unwrap().recording_retention, "all");
    let older = older.join("recording.wav");
    assert!(older.is_file());
    let expected = "录音清理范围已变化，请重新预览并确认删除";
    assert_eq!(
        service
            .configure_recording_retention("recent", 1, None)
            .err()
            .unwrap()
            .message,
        expected
    );
    File::options()
        .write(true)
        .open(&older)
        .unwrap()
        .set_times(
            FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)),
        )
        .unwrap();
    assert_eq!(
        service
            .configure_recording_retention("recent", 1, Some(&preview.token))
            .err()
            .unwrap()
            .message,
        expected
    );
    assert_eq!(service.configuration().unwrap().recording_retention, "all");
    let preview = service.preview_recording_retention("recent", 1).unwrap();
    OpenOptions::new()
        .append(true)
        .open(&older)
        .unwrap()
        .write_all(&[0, 0])
        .unwrap();
    assert_eq!(
        service
            .configure_recording_retention("recent", 1, Some(&preview.token))
            .err()
            .unwrap()
            .message,
        expected
    );
    let preview = service.preview_recording_retention("recent", 1).unwrap();
    service
        .configure_recording_retention("recent", 1, Some(&preview.token))
        .unwrap();
    assert!(!older.exists());
    assert!(
        service
            .open_meeting(&newer)
            .unwrap()
            .recording_path
            .is_some()
    );
    let preview = service.preview_recording_retention("none", 10).unwrap();
    service
        .configure_recording_retention("none", 10, Some(&preview.token))
        .unwrap();
    assert!(
        service
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .recording_path
            .is_none()
    );
    assert!(newer.join("meeting.sqlite3").exists());
}

#[test]
fn test_only_live_meetings_record_and_startup_repairs_partial_file() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Arc::default());
    desktop.configure_schedule(5, false).unwrap();
    desktop
        .configure_recording_retention("all", 10, None)
        .unwrap();
    desktop.start(request("meeting")).unwrap();
    recording(&desktop);
    let path = desktop
        .snapshot()
        .unwrap()
        .meeting
        .unwrap()
        .recording_path
        .unwrap();
    end(&desktop, false);
    assert_eq!(fs::metadata(&path).unwrap().len(), 56);
    assert!(
        !desktop
            .meeting_content("all")
            .unwrap()
            .text
            .contains("recording.wav")
    );
    assert!(
        !fs::read_to_string(path.with_file_name("meeting.json"))
            .unwrap()
            .contains("recording_path")
    );
    let events: Vec<_> = events.try_iter().collect();
    let ended = events
        .iter()
        .position(|event| event.name == "state" && event.payload["state"] == "ended")
        .unwrap();
    let last_recording = events
        .iter()
        .rposition(|event| event.name == "meeting.recording")
        .unwrap();
    assert!(last_recording < ended);
    assert_eq!(events[ended + 1].name, "finished");

    desktop.start(request("captions")).unwrap();
    recording(&desktop);
    end(&desktop, false);
    assert!(desktop.snapshot().unwrap().meeting.is_none());
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    assert!(
        desktop
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .recording_path
            .is_none()
    );
    desktop.close().unwrap();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0, 0, 0])
        .unwrap();
    let (recovered, _) = service(root.path(), Arc::default());
    let bytes = fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 58);
    assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 14);
    recovered.open_meeting(path.parent().unwrap()).unwrap();
    assert!(
        recovered
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .recording_path
            .is_some()
    );
}

#[test]
fn test_active_recording_protected_during_setting_change_and_not_silently_deleted() {
    let root = Scratch::new();
    let (service, _) = service(root.path(), Arc::default());
    service
        .configure_recording_retention("all", 10, None)
        .unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    let path = service
        .snapshot()
        .unwrap()
        .meeting
        .unwrap()
        .recording_path
        .unwrap();
    let preview = service.preview_recording_retention("none", 10).unwrap();
    assert_eq!(preview.deletion_count, 0);
    service
        .configure_recording_retention("none", 10, Some(&preview.token))
        .unwrap();
    assert!(path.exists());
    end(&service, false);
    assert!(path.exists());
    let preview = service.preview_recording_retention("none", 10).unwrap();
    assert_eq!(preview.deletion_count, 1);
    service
        .configure_recording_retention("none", 10, Some(&preview.token))
        .unwrap();
    assert!(!path.exists());
}

#[test]
fn test_recording_disk_failure_emits_one_error_without_failing_session() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (gate, control) = Gate::setup();
    *runtime.prepare_gate.lock() = Some(gate);
    let (service, events) = service(root.path(), runtime);
    service.configure_schedule(5, false).unwrap();
    service
        .configure_recording_retention("all", 10, None)
        .unwrap();
    service.start(request("meeting")).unwrap();
    control.entered();
    let directory = service.snapshot().unwrap().meeting.unwrap().directory;
    fs::create_dir(directory.join("recording.wav")).unwrap();
    control.release();
    recording(&service);
    end(&service, false);
    let errors = after_join(&events, "error");
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].payload,
        "原始录音写入失败，转写继续；已写出的部分保留，请检查磁盘空间和目录权限。"
    );
    let snapshot = service.snapshot().unwrap();
    assert_eq!(snapshot.state, "ended");
    assert_eq!(snapshot.meeting.unwrap().entries[0].text, TRANSCRIPT);
}

#[test]
fn recent_retention_at_session_end_keeps_new_recording_and_warns_on_failure() {
    for deny_delete in [false, true] {
        let root = Scratch::new();
        let old = add_recording(root.path()).join("recording.wav");
        let (service, events) = service(root.path(), Arc::default());
        service.configure_schedule(5, false).unwrap();
        service
            .configure_recording_retention("recent", 1, None)
            .unwrap();
        #[cfg(windows)]
        let locked = deny_delete.then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&old)
                .unwrap()
        });
        #[cfg(not(windows))]
        if deny_delete {
            continue;
        }
        service.start(request("meeting")).unwrap();
        recording(&service);
        let current = service
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .recording_path
            .unwrap();
        end(&service, false);
        assert_eq!(old.is_file(), deny_delete);
        assert!(current.is_file());
        assert_eq!(service.snapshot().unwrap().state, "ended");
        let errors = after_join(&events, "error");
        if deny_delete {
            assert_eq!(errors.len(), 1);
            assert_eq!(
                errors[0].payload,
                "较早的原始录音清理失败，请检查文件占用和目录权限。"
            );
        } else {
            assert!(errors.is_empty());
        }
        #[cfg(windows)]
        drop(locked);
    }
}

#[test]
fn startup_recovery_warns_for_bad_wav_and_preserves_healthy_wav_mtime() {
    let root = Scratch::new();
    let (older, newer) = chronological_recordings(root.path());
    let healthy = older.join("recording.wav");
    let broken = newer.join("recording.wav");
    fs::write(&broken, b"bad WAV header").unwrap();
    let previous = fs::metadata(&healthy).unwrap().modified().unwrap();
    let (service, events) = service(root.path(), Arc::default());
    let warnings = after_join(&events, "error");
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].payload,
        "部分原始录音修复失败，请检查会议目录权限和磁盘空间。"
    );
    assert_eq!(fs::read(&broken).unwrap(), b"bad WAV header");
    assert_eq!(
        fs::metadata(&healthy).unwrap().modified().unwrap(),
        previous
    );
    assert_eq!(service.snapshot().unwrap().state, "idle");
}
