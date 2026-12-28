mod common;

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use common::TestDir;
use lc_meetings::MeetingStore;
use lc_meetings::deletion::delete_meeting;
use lc_meetings::recordings::{
    MeetingRecording, apply_recording_retention, plan_recording_retention, recording_path,
    repair_recording, validate_retention,
};
use rusqlite::Connection;

fn recording(directory: &Path) -> MeetingRecording {
    MeetingRecording::new(directory, Arc::new(|error| panic!("{error}")), None)
}

fn meeting(root: &Path, index: i32) -> PathBuf {
    let store = MeetingStore::create(root, &format!("会议 {index}")).unwrap();
    let directory = store.directory().to_owned();
    let db = Connection::open(directory.join("meeting.sqlite3")).unwrap();
    db.execute(
        "UPDATE meeting SET started_at=?",
        [format!("2026-12-09T{index:02}:00:00+00:00")],
    )
    .unwrap();
    store.append("one", 0.0, 1.0, "保留原文").unwrap();
    let writer = recording(&directory);
    writer.append_pcm(&[0, 32].repeat(160));
    writer.finish();
    directory
}

#[test]
fn test_retention_only_removes_recordings_and_orders_by_meeting_start() {
    for (mode, count, left) in [
        ("none", 10, 0),
        ("recent", 1, 1),
        ("recent", 999, 3),
        ("all", 10, 3),
    ] {
        let root = TestDir::new();
        let dirs = [3, 1, 2].map(|index| meeting(root.path(), index));
        let plan = plan_recording_retention(root.path(), mode, count, &[]).unwrap();
        assert_eq!(plan.len(), 3 - left);
        if mode == "recent" && count == 1 {
            assert_eq!(
                plan.iter()
                    .map(|file| file.started_at.as_str())
                    .collect::<Vec<_>>(),
                ["2026-12-09T02:00:00+00:00", "2026-12-09T01:00:00+00:00"]
            );
        }
        assert_eq!(
            apply_recording_retention(root.path(), mode, count, &[], None).unwrap(),
            plan
        );
        assert_eq!(
            dirs.iter()
                .filter(|path| recording_path(path).unwrap().is_some())
                .count(),
            left
        );
        for directory in dirs {
            let store = MeetingStore::open(&directory).unwrap();
            assert_eq!(store.entries(0, None).unwrap()[0].text, "保留原文");
            assert!(directory.join("transcript.md").is_file());
        }
    }
}

#[test]
fn test_active_older_recording_is_never_removed_and_delete_meeting_removes_audio() {
    let root = TestDir::new();
    let older = meeting(root.path(), 1);
    let newer = meeting(root.path(), 2);
    let active = std::slice::from_ref(&older);
    let full_plan = plan_recording_retention(root.path(), "none", 10, &[]).unwrap();
    assert!(
        plan_recording_retention(root.path(), "recent", 1, active)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        apply_recording_retention(root.path(), "none", 10, active, Some(&full_plan))
            .unwrap_err()
            .message,
        "正在录音的会议不能清理"
    );
    assert!(recording_path(&newer).unwrap().is_some());
    apply_recording_retention(root.path(), "none", 10, active, Some(&full_plan[..1])).unwrap();
    assert!(recording_path(&older).unwrap().is_some());
    assert!(recording_path(&newer).unwrap().is_none());
    delete_meeting(root.path(), &older).unwrap();
    assert!(!older.exists());
}

#[test]
fn test_confirmed_recording_plan_is_validated_before_removing_any_file() {
    let root = TestDir::new();
    let original = meeting(root.path(), 1);
    let mut plan = plan_recording_retention(root.path(), "none", 10, &[]).unwrap();
    let mut outside = plan[0].clone();
    outside.path = root.path().join("recording.wav");
    fs::write(&outside.path, b"outside").unwrap();
    plan.push(outside.clone());
    assert_eq!(
        apply_recording_retention(root.path(), "none", 10, &[], Some(&plan))
            .unwrap_err()
            .message,
        "只能清理会议目录内的固定录音文件"
    );
    assert_eq!(fs::read(outside.path).unwrap(), b"outside");
    assert!(recording_path(&original).unwrap().is_some());
}

#[test]
fn test_retention_validation() {
    assert_eq!(
        validate_retention("bad", 10).unwrap_err().message,
        "不支持的录音保留方式"
    );
    for count in [-1, 0, 1000] {
        assert_eq!(
            validate_retention("recent", count).unwrap_err().message,
            "录音保留数量须为 1–999 的整数"
        );
    }
    assert!(validate_retention("all", 1).is_ok());
    assert!(validate_retention("all", 999).is_ok());
}

fn wav_data_len(bytes: &[u8]) -> usize {
    u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize
}

#[test]
fn test_incremental_wav_and_recover_stale_header_after_partial_write() {
    let root = TestDir::new();
    let writer = recording(root.path());
    assert!(recording_path(root.path()).unwrap().is_none());
    let pcm = 1000i16.to_le_bytes().repeat(16_000);
    writer.append_pcm(&pcm);
    assert_eq!(writer.frames(), 16_000);
    assert_eq!(wav_data_len(&fs::read(writer.path()).unwrap()), pcm.len());
    writer.finish();
    writer.finish();
    let mut file = OpenOptions::new().append(true).open(writer.path()).unwrap();
    file.write_all(&pcm).unwrap();
    file.write_all(b"x").unwrap();
    drop(file);
    repair_recording(root.path()).unwrap();
    let restored = fs::read(writer.path()).unwrap();
    assert_eq!(wav_data_len(&restored), pcm.len() * 2);
    assert_eq!(&restored[44..], pcm.repeat(2));
}

#[test]
fn test_repair_leaves_valid_recording_unchanged_without_write_access() {
    for pcm in [Vec::new(), [0, 32].repeat(160)] {
        let root = TestDir::new();
        let writer = recording(root.path());
        writer.append_pcm(&pcm);
        writer.finish();
        let path = writer.path();
        let file = OpenOptions::new().write(true).open(path).unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        file.set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        drop(file);
        let before = fs::read(path).unwrap();
        let before_modified = fs::metadata(path).unwrap().modified().unwrap();
        #[cfg(windows)]
        let _read_only = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

            let handle = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(path)
                .unwrap();
            assert!(OpenOptions::new().write(true).open(path).is_err());
            handle
        };
        repair_recording(root.path()).unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().modified().unwrap(),
            before_modified
        );
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
fn test_repair_corrects_each_stale_wav_length() {
    for offset in [4, 40] {
        let root = TestDir::new();
        let writer = recording(root.path());
        writer.append_pcm(&[0, 32].repeat(160));
        writer.finish();
        let original = fs::read(writer.path()).unwrap();
        overwrite(writer.path(), offset, &[0; 4]);
        repair_recording(root.path()).unwrap();
        assert_eq!(fs::read(writer.path()).unwrap(), original);
    }
}

#[test]
fn test_repair_truncates_half_sample_with_otherwise_correct_header() {
    let root = TestDir::new();
    let writer = recording(root.path());
    writer.append_pcm(&[0, 32].repeat(160));
    writer.finish();
    let original = fs::read(writer.path()).unwrap();
    OpenOptions::new()
        .append(true)
        .open(writer.path())
        .unwrap()
        .write_all(b"x")
        .unwrap();
    repair_recording(root.path()).unwrap();
    assert_eq!(fs::read(writer.path()).unwrap(), original);
}

#[test]
fn test_repair_rejects_invalid_header_without_changing_file() {
    for offset in [0, 8, 20, 36] {
        let root = TestDir::new();
        let writer = recording(root.path());
        writer.append_pcm(&[0, 32].repeat(160));
        writer.finish();
        overwrite(writer.path(), offset, &[255]);
        let before = fs::read(writer.path()).unwrap();
        assert_eq!(
            repair_recording(root.path()).unwrap_err().message,
            "录音 WAV 文件头无效"
        );
        assert_eq!(fs::read(writer.path()).unwrap(), before);
    }
}

fn overwrite(path: &Path, offset: u64, bytes: &[u8]) {
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(bytes).unwrap();
}

#[test]
fn test_recording_observers_can_reenter_without_locking() {
    let root = TestDir::new();
    let owner = Arc::new(OnceLock::<std::sync::Weak<MeetingRecording>>::new());
    let weak = owner.clone();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let observed = frames.clone();
    let writer = Arc::new(MeetingRecording::new(
        root.path(),
        Arc::new(|error| panic!("{error}")),
        Some(Arc::new(move || {
            let writer = weak.get().unwrap().upgrade().unwrap();
            observed.lock().unwrap().push(writer.frames());
            writer.finish();
        })),
    ));
    owner.set(Arc::downgrade(&writer)).unwrap();
    writer.append_pcm(&[0, 32]);
    writer.append_pcm(&[255, 127]);
    assert_eq!(frames.lock().unwrap().as_slice(), [1]);
    assert_eq!(writer.frames(), 1);
}

#[test]
fn test_process_termination_preserves_streamed_wav() {
    const CHILD_ROOT: &str = "LC_MEETINGS_TEST_ABORTED_WAV_DIR";
    if let Some(directory) = std::env::var_os(CHILD_ROOT) {
        let writer = recording(Path::new(&directory));
        for _ in 0..10 {
            writer.append_pcm(&[0, 32].repeat(16_000));
        }
        fs::write(Path::new(&directory).join("ready"), b"ready").unwrap();
        // Keep the writer alive with the WAV still open until the parent kills us.
        let mut input = [0];
        let _ = std::io::Read::read(&mut std::io::stdin().lock(), &mut input);
        return;
    }
    let root = TestDir::new();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "test_process_termination_preserves_streamed_wav"])
        .env(CHILD_ROOT, root.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        child.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = child.spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while !root.path().join("ready").is_file() && std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("recording child exited before reaching its wait point: {status}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let reached_wait_point = root.path().join("ready").is_file();
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(reached_wait_point);
    repair_recording(root.path()).unwrap();
    let restored = fs::read(recording_path(root.path()).unwrap().unwrap()).unwrap();
    assert_eq!(wav_data_len(&restored), 320_000);
    assert_eq!(&restored[44..], [0, 32].repeat(160_000));
}

#[test]
fn test_existing_recording_is_not_overwritten() {
    let root = TestDir::new();
    let path = root.path().join("recording.wav");
    File::create_new(&path).unwrap().write_all(b"keep").unwrap();
    let errors = Arc::new(Mutex::new(Vec::new()));
    let reported = errors.clone();
    let writer = MeetingRecording::new(
        root.path(),
        Arc::new(move |error| {
            reported.lock().unwrap().push(error.to_owned());
        }),
        None,
    );
    writer.append_pcm(&[0, 32]);
    writer.append_pcm(&[0, 32]);
    writer.finish();
    assert_eq!(errors.lock().unwrap().len(), 1);
    assert_eq!(fs::read(path).unwrap(), b"keep");
}

#[test]
fn active_writer_excluded_from_other_instance_repair_and_plan() {
    let dir = TestDir::new();
    let store = MeetingStore::create(dir.path(), "共享").unwrap();
    let writer = recording(store.directory());
    writer.append_pcm(&[1, 2, 3, 4]);
    repair_recording(store.directory()).unwrap();
    assert!(
        plan_recording_retention(dir.path(), "none", 1, &[])
            .unwrap()
            .is_empty()
    );
    writer.append_pcm(&[5, 6]);
    writer.finish();
    let plan = plan_recording_retention(dir.path(), "none", 1, &[]).unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(&fs::read(&plan[0].path).unwrap()[44..], &[1, 2, 3, 4, 5, 6]);
}
