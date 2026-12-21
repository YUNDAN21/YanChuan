mod common;

use std::fs;

use lc_meetings::MeetingStore;
use lc_meetings::deletion::{delete_meeting, meeting_for_deletion};
use lc_meetings::recordings::MeetingRecording;
use lc_meetings::store::{EXPORT_ERROR, list_meetings, timestamp};
use rusqlite::Connection;
use serde_json::Value;

use common::TestDir;

#[test]
fn test_store_durable_transcripts_dedupe_exports_and_summary_checkpoint() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), " 周会 ").unwrap();
    let first = store
        .append("s:0", 1.25, 3.5, "确认上线计划。")
        .unwrap()
        .unwrap();
    assert!(
        store
            .append("s:0", 1.25, 3.5, "重复事件")
            .unwrap()
            .is_none()
    );
    let second = store
        .append("s:1", 11.0, 16.0, "小李周五交付测试。")
        .unwrap()
        .unwrap();
    let summary = store
        .save_summary(
            std::slice::from_ref(&first),
            "- [00:00:01] 确认上线计划。",
            "test",
        )
        .unwrap();
    assert_eq!(
        (summary.first_entry, summary.last_entry),
        (first.id, first.id)
    );
    assert_eq!((summary.start_seconds, summary.end_seconds), (1.25, 3.5));
    let directory = store.directory().to_owned();
    let id = store.metadata().unwrap().id;
    assert_eq!(id.len(), 32);
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    assert_eq!(directory.file_name().unwrap().to_str().unwrap().len(), 25);
    store.close().unwrap();
    store.close().unwrap();

    let reopened = MeetingStore::open(&directory).unwrap();
    assert_eq!(reopened.metadata().unwrap().summary_cursor, first.id);
    assert_eq!(
        reopened.pending_batch(second.id, 12_000).unwrap(),
        std::slice::from_ref(&second)
    );
    assert_eq!(reopened.summaries().unwrap(), [summary]);
    assert_eq!(list_meetings(root.path()).unwrap()[0].title, "周会");
    assert!(
        fs::read_to_string(directory.join("transcript.md"))
            .unwrap()
            .contains("[00:00:11–00:00:16] 小李周五交付测试。")
    );
    assert_eq!(
        reopened
            .save_summary(&[first, second], "重复范围", "test")
            .unwrap_err()
            .message,
        "总结范围与当前进度不一致"
    );

    reopened.set_status("ended", true).unwrap();
    let metadata = reopened.metadata().unwrap();
    assert_eq!(metadata.status, "ended");
    assert!(metadata.ended_at.as_deref().unwrap().ends_with("+00:00"));
    reopened.set_status("reviewed", false).unwrap();
    assert_eq!(reopened.metadata().unwrap().ended_at, metadata.ended_at);
}

#[test]
fn test_store_validates_time_and_bounds_summary_input() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "test").unwrap();
    for (start, end) in [
        (2.0, 1.0),
        (-1.0, 2.0),
        (0.0, f64::INFINITY),
        (f64::NAN, 1.0),
    ] {
        assert_eq!(
            store
                .append("invalid", start, end, "text")
                .unwrap_err()
                .message,
            "转写时间范围无效"
        );
    }
    assert!(
        store
            .append("empty", 0.0, 1.0, " \u{1f} ")
            .unwrap()
            .is_none()
    );
    for id in 0..6 {
        store
            .append(
                &id.to_string(),
                f64::from(id),
                f64::from(id + 1),
                &"一句话".repeat(8),
            )
            .unwrap();
    }
    let through = store.last_entry().unwrap();
    let batch = store.pending_batch(through, 120).unwrap();
    assert_eq!(batch.len(), 2);
    assert!(
        batch
            .iter()
            .map(|entry| entry.markdown().chars().count())
            .sum::<usize>()
            <= 120
    );
    assert_eq!(
        store.pending_batch(through, 10).unwrap_err().message,
        "单条转写超过总结输入预算"
    );
    assert_eq!(timestamp(3662.9), "01:01:02");
    assert_eq!(timestamp(360000.75), "100:00:00");
    assert_eq!(timestamp(2.0f64.powi(80)), "335812727670730326307:16:16");
}

#[test]
fn test_committed_summary_is_published_when_export_fails_and_retry_is_local() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "导出重试").unwrap();
    let entry = store
        .append("one", 0.0, 1.0, "完整会议记录")
        .unwrap()
        .unwrap();
    let path = store.directory().join("summaries.md");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let summary = store
        .save_summary(&[entry], "已保存总结", "fixture")
        .unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 1);
    assert_eq!(store.summaries().unwrap(), [summary]);
    assert!(store.summary_errors().unwrap().is_empty());
    assert_eq!(store.export_error(), EXPORT_ERROR);
    assert!(!store.retry_export());
    fs::remove_dir(&path).unwrap();
    assert!(store.retry_export());
    assert!(store.export_error().is_empty());
    assert!(fs::read_to_string(path).unwrap().contains("已保存总结"));
    let directory = store.directory().to_owned();
    store.close().unwrap();
    let reopened = MeetingStore::open(&directory).unwrap();
    assert_eq!(reopened.metadata().unwrap().summary_cursor, 1);
    assert_eq!(reopened.summaries().unwrap()[0].text, "已保存总结");
}

#[test]
fn test_saving_a_summary_rewrites_only_summary_exports() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "部分导出").unwrap();
    for index in 0..5 {
        store
            .append(
                &format!("k{index}"),
                f64::from(index),
                f64::from(index + 1),
                &format!("第{index}句"),
            )
            .unwrap();
    }
    let path = store.directory().join("transcript.md");
    fs::write(&path, "保留本地修改").unwrap();
    let last_entry = store.last_entry().unwrap();
    let batch = store.pending_batch(last_entry, 50).unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["第0句", "第1句"]
    );
    let summary = store.save_summary(&batch, "前两句总结", "fixture").unwrap();
    assert_eq!(store.last_summary().unwrap(), Some(summary));
    assert_eq!(fs::read_to_string(&path).unwrap(), "保留本地修改");
    assert!(
        fs::read_to_string(store.directory().join("summaries.md"))
            .unwrap()
            .contains("前两句总结")
    );
    assert_eq!(
        store
            .pending_batch(last_entry, 12_000)
            .unwrap()
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["第2句", "第3句", "第4句"]
    );

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let last = store.append("tail", 5.0, 6.0, "余句").unwrap().unwrap();
    assert_eq!(store.export_error(), EXPORT_ERROR);
    fs::remove_dir(&path).unwrap();
    let batch = store.pending_batch(last.id, 12_000).unwrap();
    store.save_summary(&batch, "其余总结", "fixture").unwrap();
    assert!(fs::read_to_string(&path).unwrap().contains("余句"));
    assert!(store.export_error().is_empty());
}

#[test]
fn test_locked_transcript_export_keeps_entries_and_heals_on_next_append() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "导出占用").unwrap();
    let path = store.directory().join("transcript.md");
    assert!(store.append("one", 0.0, 1.0, "第一句").unwrap().is_some());
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        store.append("two", 1.0, 2.0, "第二句").unwrap().unwrap().id,
        2
    );
    assert_eq!(store.export_error(), EXPORT_ERROR);
    assert!(store.append("three", 2.0, 3.0, "第三句").unwrap().is_some());
    assert_eq!(store.export_error(), EXPORT_ERROR);
    assert_eq!(
        store
            .entries(0, None)
            .unwrap()
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>(),
        ["第一句", "第二句", "第三句"]
    );
    fs::remove_dir(&path).unwrap();
    store.append("four", 3.0, 4.0, "第四句").unwrap();
    assert!(store.export_error().is_empty());
    let text = fs::read_to_string(&path).unwrap();
    for line in ["第一句", "第二句", "第三句", "第四句"] {
        assert!(text.contains(line));
    }
    store.append("five", 4.0, 5.0, "第五句").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap().matches("第五句").count(),
        1
    );
}

#[test]
fn test_rename_and_canonical_complete_content() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "").unwrap();
    assert_eq!(store.metadata().unwrap().title, "未命名会议");
    let first = store.append("a", 0.0, 2.0, "会议原文").unwrap().unwrap();
    store.save_summary(&[first], "会议总结", "fixture").unwrap();
    store.append("b", 2.0, 3.0, "还没有总结").unwrap();
    for invalid in ["  ", "a\nb", "a\rb"] {
        assert_eq!(
            store.rename(invalid).unwrap_err().message,
            "会议名称须为非空单行文字"
        );
    }
    assert_eq!(store.rename(" 工作周会 ").unwrap().title, "工作周会");
    let snapshot = store.context_snapshot().unwrap();
    assert_eq!(snapshot.meeting_id, store.metadata().unwrap().id);
    assert_eq!(snapshot.through_entry, 2);
    assert_eq!(snapshot.content, store.content("all").unwrap());
    assert!(snapshot.content.starts_with("# 工作周会\n\n开始时间："));
    assert!(snapshot.content.contains("还没有总结"));
    assert!(snapshot.content.contains("会议总结"));
    assert!(!store.content("transcript").unwrap().contains("会议总结"));
    assert!(!store.content("summaries").unwrap().contains("会议原文"));
    assert_eq!(
        store.content("other").unwrap_err().message,
        "不支持的会议内容类型"
    );
    assert_eq!(store.metadata().unwrap().summary_cursor, 1);

    for index in 2..350 {
        store
            .append(
                &format!("long:{index}"),
                f64::from(index),
                f64::from(index + 1),
                &format!("第{index}条"),
            )
            .unwrap();
    }
    let directory = store.directory().to_owned();
    store.rename("重命名会议").unwrap();
    assert_eq!(store.directory(), directory);
    assert!(
        store
            .content("all")
            .unwrap()
            .contains("[00:05:49–00:05:50] 第349条")
    );
    for (kind, filename) in [
        ("transcript", "transcript.md"),
        ("summaries", "summaries.md"),
    ] {
        let disk = fs::read_to_string(directory.join(filename))
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(store.content(kind).unwrap(), disk);
    }
    store.close().unwrap();
    assert_eq!(
        MeetingStore::open(&directory)
            .unwrap()
            .metadata()
            .unwrap()
            .title,
        "重命名会议"
    );
}

#[test]
fn test_summary_and_cursor_share_a_transaction() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "事务").unwrap();
    let entry = store.append("a", 0.0, 1.0, "转写").unwrap().unwrap();
    let db = Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_cursor BEFORE UPDATE OF summary_cursor ON meeting \
        BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )
    .unwrap();
    assert!(
        store
            .save_summary(std::slice::from_ref(&entry), "总结", "fixture")
            .is_err()
    );
    assert!(store.summaries().unwrap().is_empty());
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    db.execute("DROP TRIGGER fail_cursor", []).unwrap();
    store.record_summary_error("合成错误").unwrap();
    assert_eq!(store.summary_errors().unwrap()[0].message, "合成错误");
    assert_eq!(
        store
            .save_summary(&[entry], "总结", "fixture")
            .unwrap()
            .last_entry,
        1
    );
}

#[test]
fn test_concurrent_transcript_append_is_deduplicated() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "并发").unwrap();
    std::thread::scope(|scope| {
        let threads = (0..8)
            .map(|_| scope.spawn(|| store.append("same", 0.0, 1.0, "一句").unwrap().is_some()))
            .collect::<Vec<_>>();
        let inserted = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .filter(|value| *value)
            .count();
        assert_eq!(inserted, 1);
    });
    assert_eq!(store.entries(0, None).unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(store.directory().join("transcript.md"))
            .unwrap()
            .matches("一句")
            .count(),
        1
    );
}

#[test]
fn test_delete_only_selected_meeting_database_conversation_and_exports() {
    let fixtures = TestDir::new();
    let root = fixtures.path().join("meetings");
    let store = MeetingStore::create(&root, "删除这条").unwrap();
    let entry = store.append("a", 0.0, 2.0, "会议原文").unwrap().unwrap();
    store.save_summary(&[entry], "会议总结", "fixture").unwrap();
    let directory = store.directory().to_owned();
    let id = store.metadata().unwrap().id;
    store.close().unwrap();
    {
        let db = Connection::open(directory.join("meeting.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE chat_message (text TEXT); INSERT INTO chat_message VALUES('合成回答')",
        )
        .unwrap();
    }
    let store = MeetingStore::open(&directory).unwrap();
    assert_eq!(store.metadata().unwrap().id, id);
    store.rename("仍含已有聊天表").unwrap();
    store.close().unwrap();
    {
        let db = Connection::open(directory.join("meeting.sqlite3")).unwrap();
        assert_eq!(
            db.query_row("SELECT text FROM chat_message", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "合成回答"
        );
    }
    let other = MeetingStore::create(&root, "保留这条").unwrap();
    let recording = fixtures.path().join("recording.wav");
    let settings = fixtures.path().join("settings.json");
    fs::write(&recording, b"keep recording").unwrap();
    fs::write(&settings, b"keep settings").unwrap();
    let deleted = delete_meeting(&root, &directory).unwrap();
    assert_eq!(deleted.id, id);
    assert!(!directory.exists());
    assert!(other.directory().exists());
    assert_eq!(list_meetings(&root).unwrap()[0].title, "保留这条");
    assert_eq!(fs::read(recording).unwrap(), b"keep recording");
    assert_eq!(fs::read(settings).unwrap(), b"keep settings");
    assert_eq!(
        delete_meeting(&root, &directory).unwrap_err().message,
        "会议记录不存在"
    );
}

#[test]
fn test_delete_rejects_root_outside_nested_and_non_meeting_targets() {
    let fixtures = TestDir::new();
    let root = fixtures.path().join("meetings");
    let outside = MeetingStore::create(&fixtures.path().join("outside"), "外部").unwrap();
    let store = MeetingStore::create(&root, "内部").unwrap();
    let ordinary = root.join("ordinary");
    fs::create_dir(&ordinary).unwrap();
    fs::write(ordinary.join("keep.txt"), "keep").unwrap();
    for candidate in [
        &root,
        fixtures.path(),
        outside.directory(),
        &store.directory().join("nested"),
    ] {
        assert_eq!(
            delete_meeting(&root, candidate).unwrap_err().message,
            "只能删除会议记录目录中的单个会议"
        );
    }
    assert_eq!(
        delete_meeting(&root, &ordinary).unwrap_err().message,
        "会议记录不存在"
    );
    let empty = MeetingStore::create(&root, "空记录").unwrap();
    empty.close().unwrap();
    Connection::open(empty.directory().join("meeting.sqlite3"))
        .unwrap()
        .execute("DELETE FROM meeting", [])
        .unwrap();
    assert_eq!(
        meeting_for_deletion(&root, empty.directory())
            .unwrap_err()
            .message,
        "会议记录无效"
    );
    assert!(store.directory().join("meeting.sqlite3").exists());
    assert!(outside.directory().join("meeting.sqlite3").exists());
    assert!(ordinary.join("keep.txt").exists());
}

#[cfg(windows)]
#[test]
fn test_delete_rejects_windows_junction_without_touching_target() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let fixtures = TestDir::new();
    let root = fixtures.path().join("meetings");
    let store = MeetingStore::create(&root, "保留").unwrap();
    store.close().unwrap();
    let outside = fixtures.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "keep").unwrap();
    let junction = store.directory().join("linked");
    let output = Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        delete_meeting(&root, store.directory())
            .unwrap_err()
            .message,
        "会议记录包含链接目录或文件，无法删除"
    );
    assert_eq!(
        delete_meeting(&root, &junction).unwrap_err().message,
        "会议记录包含链接目录或文件，无法删除"
    );
    assert_eq!(
        fs::read_to_string(outside.join("keep.txt")).unwrap(),
        "keep"
    );
    assert!(store.directory().join("meeting.sqlite3").exists());
    fs::remove_dir(junction).unwrap();
}

#[test]
fn python_store_wav_and_sqlite_master_match_disk_bytes() {
    let fixtures: Value =
        serde_json::from_str(include_str!("fixtures/meeting_store.json")).unwrap();
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "初始标题").unwrap();
    let expected = &fixtures["metadata"];
    let db = Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
    db.execute(
        "UPDATE meeting SET id=?, started_at=?",
        [
            expected["id"].as_str().unwrap(),
            expected["started_at"].as_str().unwrap(),
        ],
    )
    .unwrap();
    store.rename(expected["title"].as_str().unwrap()).unwrap();
    let first = store
        .append("one", 0.0, 2.75, " 第一句。\n接上一句。 ")
        .unwrap()
        .unwrap();
    store.append("two", 3662.9, 3664.0, " 收尾。 ").unwrap();
    store
        .save_summary(&[first], "第一段结论。", "fixture")
        .unwrap();
    store.set_status("ended", true).unwrap();
    db.execute(
        "UPDATE meeting SET ended_at=?",
        [expected["ended_at"].as_str().unwrap()],
    )
    .unwrap();
    store.export().unwrap();
    let recorded = [0, 0, 0, 32, 0, 128, 255, 127];
    let recording = MeetingRecording::new(
        store.directory(),
        std::sync::Arc::new(|error| panic!("{error}")),
        None,
    );
    recording.append_pcm(&recorded[..4]);
    recording.append_pcm(&recorded[4..]);
    recording.finish();
    let wav = fs::read(recording.path()).unwrap();
    let expected_wav = fixtures["wav_hex"].as_str().unwrap();
    assert_eq!(wav.len() * 2, expected_wav.len());
    for (index, byte) in wav.iter().enumerate() {
        assert_eq!(
            *byte,
            u8::from_str_radix(&expected_wav[index * 2..index * 2 + 2], 16).unwrap()
        );
    }
    let mut master = db
        .prepare("SELECT type,name,tbl_name,sql FROM sqlite_master ORDER BY name")
        .unwrap();
    let rows = master
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        serde_json::to_value(rows).unwrap(),
        fixtures["sqlite_master"]
    );
    for (file, key) in [
        ("meeting.json", "meeting_json"),
        ("transcript.md", "transcript_md"),
        ("summaries.md", "summaries_md"),
    ] {
        let oracle = fixtures[key].as_str().unwrap();
        let oracle = if cfg!(windows) {
            oracle.to_owned()
        } else {
            oracle.replace("\r\n", "\n")
        };
        assert_eq!(
            fs::read(store.directory().join(file)).unwrap(),
            oracle.as_bytes(),
            "{file}"
        );
    }
    assert_eq!(
        store.content("all").unwrap(),
        fixtures["content"].as_str().unwrap()
    );
}

#[test]
fn test_list_reads_committed_metadata_even_when_exports_fail_or_are_missing() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "旧名").unwrap();
    let directory = store.directory();
    let json = directory.join("meeting.json");
    let original = fs::read(&json).unwrap();
    let entry = store.append("1", 0.0, 1.0, "已保存").unwrap().unwrap();
    for name in ["transcript.md", "summaries.md", "meeting.json"] {
        let barrier = directory.join(format!("{name}.tmp"));
        fs::create_dir(&barrier).unwrap();
        let title = format!("新名 {name}");
        let metadata = store.rename(&title).unwrap();
        assert_eq!(store.export_error(), EXPORT_ERROR);
        let listed = list_meetings(root.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, metadata.id);
        assert_eq!(listed[0].title, title);
        assert_eq!(store.entries(0, None).unwrap(), [entry.clone()]);
        fs::remove_dir(&barrier).unwrap();
        assert!(store.retry_export());
    }
    store.save_summary(&[entry], "总结", "fixture").unwrap();
    store.set_status("ended", true).unwrap();
    let saved = store.metadata().unwrap();
    store.close().unwrap();
    for data in [None, Some(b"broken".as_slice()), Some(original.as_slice())] {
        if let Some(bytes) = data {
            fs::write(&json, bytes).unwrap();
        } else {
            fs::remove_file(&json).unwrap();
        }
        let items = list_meetings(root.path()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, saved.title);
        assert_eq!(items[0].summary_cursor, 1);
        assert_eq!(items[0].ended_at, saved.ended_at);
        assert_eq!(items[0].status, "ended");
        assert_eq!(fs::read(&json).ok().as_deref(), data);
    }
}

#[test]
fn test_list_cache_follows_wal_rename_checkpoint_and_replacement() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "初始").unwrap();
    store.close().unwrap();
    let mut cache = lc_meetings::store::MeetingListCache::default();
    for _ in 0..2 {
        assert_eq!(cache.list(root.path()).unwrap()[0].title, "初始");
    }
    let live = MeetingStore::open(store.directory()).unwrap();
    let barrier = store.directory().join("meeting.json.tmp");
    fs::create_dir(&barrier).unwrap();
    for title in ["改名", "再改"] {
        live.rename(title).unwrap();
        assert_eq!(live.export_error(), EXPORT_ERROR);
        assert_eq!(cache.list(root.path()).unwrap()[0].title, title);
        cache.invalidate(live.directory());
        assert_eq!(cache.list(root.path()).unwrap()[0].title, title);
    }
    live.close().unwrap();
    assert_eq!(cache.list(root.path()).unwrap()[0].title, "再改");
    fs::write(store.directory().join("meeting.sqlite3"), "broken").unwrap();
    assert!(cache.list(root.path()).unwrap().is_empty());
}

#[test]
fn test_list_isolates_bad_database_without_requiring_body_tables() {
    let root = TestDir::new();
    let missing = root.path().join("missing");
    assert!(list_meetings(&missing).unwrap().is_empty());
    fs::write(&missing, "not a directory").unwrap();
    assert!(list_meetings(&missing).is_err());
    let store = MeetingStore::create(root.path(), "元数据").unwrap();
    store.close().unwrap();
    let db = Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
    db.execute_batch("DROP TABLE transcript; DROP TABLE summary; DROP TABLE summary_error;")
        .unwrap();
    let bad = root.path().join("bad");
    fs::create_dir(&bad).unwrap();
    fs::write(bad.join("meeting.sqlite3"), b"bad database").unwrap();
    fs::copy(
        store.directory().join("meeting.json"),
        bad.join("meeting.json"),
    )
    .unwrap();
    let meetings = list_meetings(root.path()).unwrap();
    assert_eq!(meetings.len(), 1);
    assert_eq!(meetings[0].directory, store.directory());
}

#[test]
fn test_list_skips_malformed_exports_and_keeps_descending_directory_order() {
    let root = TestDir::new();
    let first = MeetingStore::create(root.path(), "甲").unwrap();
    let second = MeetingStore::create(root.path(), "乙").unwrap();
    let malformed = root.path().join("malformed");
    fs::create_dir(&malformed).unwrap();
    fs::write(malformed.join("meeting.json"), b"{not json}").unwrap();
    let mut paths = [first.directory(), second.directory()];
    paths.sort_by(|a, b| b.cmp(a));
    let result = list_meetings(root.path()).unwrap();
    assert_eq!(
        result
            .iter()
            .map(|item| item.directory.as_path())
            .collect::<Vec<_>>(),
        paths
    );
}

#[test]
fn python_database_fixture_can_be_reopened_and_modified() {
    let root = TestDir::new();
    let directory = root.path().join("python-meeting");
    fs::create_dir(&directory).unwrap();
    fs::write(
        directory.join("meeting.sqlite3"),
        include_bytes!("fixtures/python_meeting.sqlite3"),
    )
    .unwrap();
    let fixture: Value = serde_json::from_str(include_str!("fixtures/meeting_store.json")).unwrap();
    let store = MeetingStore::open(&directory).unwrap();
    assert_eq!(
        serde_json::to_value(store.metadata().unwrap()).unwrap(),
        fixture["metadata"]
    );
    assert_eq!(
        store.content("all").unwrap(),
        fixture["content"].as_str().unwrap()
    );
    assert!(store.append("one", 1.0, 2.0, "重复").unwrap().is_none());
    store.rename("跨实现改名").unwrap();
    store.append("three", 3665.0, 3666.0, "跨实现新增").unwrap();
    let batch = store.pending_batch(3, 12_000).unwrap();
    assert_eq!(
        batch.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(
        store
            .save_summary(&batch, "跨实现总结", "fixture")
            .unwrap()
            .last_entry,
        3
    );
    store.close().unwrap();
    let reopened = MeetingStore::open(&directory).unwrap();
    assert_eq!(reopened.metadata().unwrap().title, "跨实现改名");
    assert_eq!(reopened.metadata().unwrap().summary_cursor, 3);
    assert!(reopened.content("all").unwrap().contains("跨实现新增"));
}
