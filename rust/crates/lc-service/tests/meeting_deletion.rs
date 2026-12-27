mod e1_support;
mod support;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use e1_support::*;
use lc_service::ServiceFacade;
use serde_json::json;
use support::Scratch;

#[test]
fn test_delete_history_preserves_current_and_delete_current_resets_snapshot() {
    let root = Scratch::new();
    let earlier = historical_meeting(root.path(), "第一条");
    let latest = historical_meeting(root.path(), "第二条");
    let (service, events) = service(root.path(), Arc::default());
    let current = service.open_meeting(&latest).unwrap().metadata.id;
    assert!(!service.delete_meeting(&earlier).unwrap().current);
    assert!(!earlier.exists());
    assert_eq!(
        service.snapshot().unwrap().meeting.unwrap().metadata.id,
        current
    );
    assert!(service.delete_meeting(&latest).unwrap().current);
    let snapshot = service.snapshot().unwrap();
    assert!(!latest.exists());
    assert!(snapshot.meeting.is_none());
    assert_eq!(snapshot.state, "idle");
    assert!(snapshot.session_id.is_none());
    assert_eq!(
        service.meeting_content("all").unwrap_err().message,
        "请先打开会议"
    );
    assert_eq!(
        service.chat_list().unwrap(),
        json!({"meeting_id":null,"messages":[]})
    );
    assert!(service.list_meetings().unwrap().is_empty());
    let events: Vec<_> = events.try_iter().collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.name == "meeting.deleted")
            .count(),
        2
    );
    assert_eq!(events[events.len() - 2].payload["state"], "idle");
    assert_eq!(events.last().unwrap().payload["current"], true);
}

#[test]
fn test_current_recording_cannot_be_deleted_and_survives_stop() {
    let root = Scratch::new();
    let (service, _) = service(root.path(), Arc::default());
    service.start(request("meeting")).unwrap();
    recording(&service);
    let directory = service.snapshot().unwrap().meeting.unwrap().directory;
    assert_eq!(
        service.delete_meeting(&directory).unwrap_err().message,
        "请先结束当前任务"
    );
    assert!(directory.exists());
    end(&service, false);
    assert_eq!(
        service.snapshot().unwrap().meeting.unwrap().entries[0].text,
        TRANSCRIPT
    );
    assert!(service.delete_meeting(&directory).unwrap().current);
}

#[test]
fn test_delete_waits_for_manual_summary_to_finish_before_permitting() {
    let root = Scratch::new();
    let hook = Arc::new(FakeSummary::default());
    let directory = historical_meeting(root.path(), "总结中");
    let (service, _) = with_options(
        options(root.path()),
        Arc::default(),
        Arc::new(NoHttp),
        Some(hook.clone()),
        LIMIT,
    );
    service.open_meeting(&directory).unwrap();
    assert!(service.summary_request().unwrap());
    assert!(service.snapshot().unwrap().summary_busy);
    assert_eq!(
        service.delete_meeting(&directory).unwrap_err().message,
        "该会议正在总结，请等总结完成后再删除"
    );
    assert!(directory.exists());
    hook.busy.store(false, SeqCst);
    let observer = hook.observer.lock().clone().unwrap();
    observer(lc_meetings::worker::SummaryUpdate::Busy(false));
    assert!(!service.snapshot().unwrap().summary_busy);
    assert!(service.delete_meeting(&directory).unwrap().current);
}

#[test]
#[cfg(windows)]
fn test_delete_failure_reopens_current_record_without_emitting_deleted() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = Scratch::new();
    let directory = historical_meeting(root.path(), "保留");
    let (service, events) = service(root.path(), Arc::default());
    let original = service.open_meeting(&directory).unwrap();
    // Hold the database open for reads and writes while denying Windows file deletion.
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(directory.join("meeting.sqlite3"))
        .unwrap();
    assert_eq!(
        service.delete_meeting(&directory).unwrap_err().message,
        "删除失败，请关闭占用会议文件的程序后重试"
    );
    let current = service.snapshot().unwrap().meeting.unwrap();
    assert_eq!(current.metadata.id, original.metadata.id);
    assert_eq!(current.entries, original.entries);
    assert!(directory.join("meeting.sqlite3").exists());
    let events: Vec<_> = events.try_iter().collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.name == "meeting.loaded")
            .count(),
        2
    );
    assert!(!events.iter().any(|event| event.name == "meeting.deleted"));
    drop(locked);
    assert!(service.delete_meeting(&directory).unwrap().current);
}

#[test]
fn delete_meeting_refuses_requests_while_close_joins_worker() {
    let root = Scratch::new();
    let directory = historical_meeting(root.path(), "保留");
    let runtime = Arc::new(FakeRuntime::default());
    let (preparation, gate) = Gate::setup();
    *runtime.prepare_gate.lock() = Some(preparation);
    let (service, _) = service(root.path(), runtime);
    service.start(request("captions")).unwrap();
    gate.entered();
    let closing = {
        let service = service.clone();
        std::thread::spawn(move || service.close().unwrap())
    };
    until(|| service.snapshot().unwrap().state == "draining");
    let deletion = service.delete_meeting(&directory);
    gate.release();
    closing.join().unwrap();
    assert_eq!(deletion.unwrap_err().message, "应用正在退出");
    assert!(directory.is_dir());
}
