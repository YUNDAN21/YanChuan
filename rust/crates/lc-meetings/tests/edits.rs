mod common;

use std::fs;

use common::TestDir;
use lc_meetings::{
    MeetingStore,
    store::{EditAction, RecognizedText, TextEdit},
};
use rusqlite::Connection;

fn edit(id: i64, revision: u32, start: u32, expected: &str, replacement: &str) -> TextEdit {
    TextEdit {
        entry_id: id,
        revision,
        action: EditAction::Replace {
            start_utf16: start,
            end_utf16: start + expected.encode_utf16().count() as u32,
            expected: expected.into(),
            replacement: replacement.into(),
        },
    }
}

fn undo(id: i64, revision: u32) -> TextEdit {
    TextEdit {
        entry_id: id,
        revision,
        action: EditAction::Undo {},
    }
}

#[test]
fn first_pass_only_and_both_automatic_changes_are_reviewable_but_not_exported() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", false).unwrap();
    let original = "会议提示后";
    store.append("live:0", 0., 1., "无改动").unwrap();
    assert!(store.review_text(1).unwrap().unprompted.is_none());
    for (i, automatic) in [original, "会议纠错后"].into_iter().enumerate() {
        let r = RecognizedText {
            text: automatic,
            original: (i == 1).then_some(original),
            speaker: None,
        }
        .with_first_pass(Some("会议初次读法"));
        store
            .append_recognition(
                &format!("live:{}", i + 1),
                1. + i as f64,
                2. + i as f64,
                r,
                None,
            )
            .unwrap();
    }
    let current = store
        .edit_text(edit(2, 0, 0, "会议提示后", "改正"))
        .unwrap();
    assert_eq!(current.entry.text, "改正");
    let dir = store.directory().to_owned();
    let md = fs::read_to_string(dir.join("transcript.md")).unwrap();
    assert!(!md.contains("初次读法") && !md.contains("提示后") && md.contains("改正"));
    assert!(
        !store
            .context_snapshot()
            .unwrap()
            .content
            .contains("初次读法")
    );
    store.close().unwrap();
    let again = MeetingStore::open(&dir).unwrap();
    let history = again.corrections().unwrap();
    assert_eq!(history.len(), 2);
    for (i, item) in history.iter().enumerate() {
        let row = again.review_text(2 + i as i64).unwrap();
        assert_eq!(row.unprompted.as_deref(), Some("会议初次读法"));
        assert_eq!(item.unprompted, row.unprompted);
        assert_eq!(item.original, original);
        assert_eq!(item.original, row.original);
        assert_eq!(item.text, row.automatic);
    }
    assert_eq!(again.edit_text(undo(2, 1)).unwrap().entry.text, original);
    assert_eq!(
        again.review_text(2).unwrap().unprompted.as_deref(),
        Some("会议初次读法")
    );
}

#[test]
fn second_occurrence_after_astral_char_keeps_automatic_stages_speaker_and_old_chat_snapshot() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", false).unwrap();
    store.enable_speakers(vec!["讲者甲".into()]).unwrap();
    let automatic = "🎙言川字幕，言川字幕。";
    let original = "🎙延川字幕，延川字幕。";
    let before = store
        .append_recognition(
            "live:0",
            0.,
            3.,
            RecognizedText {
                text: automatic,
                original: Some(original),
                speaker: Some(1),
            },
            None,
        )
        .unwrap()
        .unwrap();
    let mut binding = store.speakers().unwrap().unwrap().settings;
    binding.bindings.insert(1, "讲者甲".into());
    let speakers = store.update_speakers(binding).unwrap();
    let prior = store.reference_snapshot().unwrap();
    let summary = store
        .save_summary(std::slice::from_ref(&before), "旧总结保留", "fixture")
        .unwrap();
    let metadata = store.metadata().unwrap();
    assert!(store.edit_states().unwrap().unwrap().is_empty());
    let corrected = store
        .edit_text(edit(1, 0, 7, "言川字幕", "言川笔记"))
        .unwrap();
    assert_eq!(corrected.entry.text, "🎙言川字幕，言川笔记。");
    assert_eq!(corrected.entry.id, before.id);
    assert_eq!(corrected.entry.start_seconds, before.start_seconds);
    assert_eq!(corrected.entry.end_seconds, before.end_seconds);
    assert_eq!(corrected.entry.source_key, before.source_key);
    assert_eq!(store.metadata().unwrap(), metadata);
    assert!(corrected.state.changed && corrected.state.can_undo);
    assert_eq!(store.summaries().unwrap(), [summary]);
    assert_eq!(store.speakers().unwrap().unwrap(), speakers);
    assert_eq!(store.corrections().unwrap()[0].text, automatic);
    assert_eq!(store.corrections().unwrap()[0].original, original);
    let recent = store.reference_snapshot().unwrap();
    let search = |s: &lc_meetings::meeting_reference::MeetingReference| {
        s.search(&["言川笔记".into()], 0, 8).unwrap()["matches"].clone()
    };
    assert_eq!(search(&prior), 0);
    assert_eq!(search(&recent), 1);
    assert!(
        store
            .context_snapshot()
            .unwrap()
            .content
            .contains("言川笔记")
    );
    let directory = store.directory().to_owned();
    let exported = fs::read_to_string(directory.join("transcript.md"))
        .unwrap()
        .replace("\r\n", "\n");
    assert!(exported.contains("讲者甲：🎙言川字幕，言川笔记。"));
    assert_eq!(exported, store.content("transcript").unwrap());
    store.close().unwrap();
    let opened = MeetingStore::open(&directory).unwrap();
    let review = opened.review_text(1).unwrap();
    assert_eq!(review.current, corrected.entry.text);
    assert_eq!(review.original, original);
    assert_eq!(review.automatic, automatic);
    assert_eq!(review.state, opened.edit_states().unwrap().unwrap()[&1]);
    assert_eq!(opened.edit_text(undo(1, 1)).unwrap().entry, before);
    assert!(!opened.review_text(1).unwrap().state.changed);
}

#[test]
fn undo_revisions_never_repeat_across_reopen_and_new_branch() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", false).unwrap();
    store.append("live:0", 0., 1., "甲甲").unwrap();
    store.edit_text(edit(1, 0, 1, "甲", "乙")).unwrap();
    store.edit_text(edit(1, 1, 0, "甲", "丙")).unwrap();
    assert_eq!(store.edit_text(undo(1, 2)).unwrap().entry.text, "甲乙");
    store.edit_text(edit(1, 3, 0, "甲", "丁丁")).unwrap();
    assert_eq!(store.review_text(1).unwrap().current, "丁丁乙");
    let dir = store.directory().to_owned();
    store.close().unwrap();
    let open = MeetingStore::open(&dir).unwrap();
    assert_eq!(open.edit_text(undo(1, 4)).unwrap().entry.text, "甲乙");
    assert!(open.edit_text(undo(1, 1)).is_err());
    let done = open.edit_text(undo(1, 5)).unwrap();
    assert_eq!(done.entry.text, "甲甲");
    assert_eq!(done.state.revision, 6);
    assert!(!done.state.changed && !done.state.can_undo);
    assert!(open.edit_text(edit(1, 0, 1, "甲", "乙")).is_err());
    assert!(open.edit_text(undo(1, 6)).is_err());
    assert_eq!(open.review_text(1).unwrap().original, "甲甲");
    assert!(open.corrections().unwrap().is_empty());
}

#[test]
fn reject_wrong_scope_missing_id_bad_utf16_and_partial_writes() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", false).unwrap();
    store.append("live:0", 0., 1., "a𠮷错词").unwrap();
    store.append("live:1", 1., 2., "下一条").unwrap();
    for invalid in [
        edit(1, 0, 2, "错词", "标准"),
        edit(1, 0, 1, "a", "乙"),
        edit(1, 0, 0, "错词", "乙"),
        edit(1, 0, 3, "错词下", "标准"),
        edit(1, 0, 3, "错词", "错词"),
        edit(1, 0, 3, "错词", "\n"),
        edit(1, 0, 3, "错词", "内\n容"),
        edit(1, 0, 3, "错词", ""),
        edit(1, 0, 3, "错词", &"太".repeat(513)),
        edit(2, 0, 3, "错词", "标准"),
        edit(3, 0, 0, "下一条", "标准"),
        edit(1, 1, 3, "错词", "标准"),
        undo(1, 0),
    ] {
        assert!(store.edit_text(invalid).is_err());
    }
    assert!(store.edit_states().unwrap().unwrap().is_empty());
    let db = Connection::open(store.directory().join("meeting.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fake_error BEFORE UPDATE ON transcript BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(store.edit_text(edit(1, 0, 3, "错词", "标准")).is_err());
    assert!(store.edit_states().unwrap().unwrap().is_empty());
    assert_eq!(store.entries(0, None).unwrap()[0].text, "a𠮷错词");
    db.execute_batch("DROP TRIGGER fake_error").unwrap();
    assert_eq!(
        store
            .edit_text(edit(1, 0, 1, "𠮷", "吉"))
            .unwrap()
            .entry
            .text,
        "a吉错词"
    );
    assert_eq!(store.entries(0, None).unwrap()[1].text, "下一条");
}

#[test]
fn file_cursor_including_empty_window_survives_edit_and_resume() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", true).unwrap();
    store.bind_file("fixture", Some(4000)).unwrap();
    store.commit_file_window(0, 0., 1., "", 1., false).unwrap();
    store
        .commit_file_window(1, 1., 2., "错写", 2., false)
        .unwrap();
    store.set_status("stopped", true).unwrap();
    let before = store.file_cursor(2).unwrap();
    store.edit_text(edit(1, 0, 0, "错写", "标准")).unwrap();
    assert_eq!(store.file_cursor(2).unwrap(), before);
    store.begin_resume(2, "fixture").unwrap();
    store
        .commit_file_window(2, 2., 4., "后续", 4., true)
        .unwrap();
    assert!(store.metadata().unwrap().file_progress.unwrap().eof);
    let rows = store.pending_batch(2, 1000).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].source_key, "file:1");
    assert_eq!(rows[0].text, "标准");
    assert_eq!(rows[1].text, "后续");
}

#[test]
fn legacy_has_no_edit_tables_and_no_implicit_migration() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "历史").unwrap();
    store.append("live:0", 0., 1., "留存").unwrap();
    let dir = store.directory().to_owned();
    store.close().unwrap();
    let opened = MeetingStore::open(&dir).unwrap();
    assert!(opened.edit_states().unwrap().is_none());
    assert!(opened.edit_text(edit(1, 0, 0, "留存", "禁止")).is_err());
    assert!(opened.review_text(1).is_err());
    assert!(opened.edit_states().unwrap().is_none());
    assert_eq!(opened.entries(0, None).unwrap()[0].text, "留存");
}

#[test]
fn failed_export_does_not_hide_or_repeat_a_committed_edit() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", false).unwrap();
    store.append("live:0", 0., 1., "错写").unwrap();
    let dir = store.directory().join("transcript.md.tmp");
    fs::create_dir(&dir).unwrap();
    let change = edit(1, 0, 0, "错写", "标准");
    store.edit_text(change.clone()).unwrap();
    assert!(!store.export_error().is_empty());
    assert!(store.edit_text(change).is_err());
    assert_eq!(store.review_text(1).unwrap().current, "标准");
    fs::remove_dir(&dir).unwrap();
    assert!(store.retry_export());
    assert!(
        fs::read_to_string(store.directory().join("transcript.md"))
            .unwrap()
            .contains("标准")
    );
}

#[test]
fn suggestions_are_review_only_and_follow_manual_edit_history() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "演示", false).unwrap();
    let input = RecognizedText {
        text: "原词",
        original: None,
        speaker: None,
    }
    .with_first_pass(None)
    .with_suggestion(Some("术语"));
    store
        .append_recognition("live:1", 0., 1., input, None)
        .unwrap();
    assert_eq!(
        store.review_text(1).unwrap().suggestion.as_deref(),
        Some("术语")
    );
    assert!(!store.content("transcript").unwrap().contains("术语"));
    assert!(!store.context_snapshot().unwrap().content.contains("术语"));
    store.edit_text(edit(1, 0, 0, "原词", "手动")).unwrap();
    assert_eq!(store.review_text(1).unwrap().suggestion, None);
    store.edit_text(undo(1, 1)).unwrap();
    assert_eq!(
        store.review_text(1).unwrap().suggestion.as_deref(),
        Some("术语")
    );
}

#[test]
fn reference_invalidates_after_external_edit_and_append() {
    let root = TestDir::new();
    let reader = MeetingStore::create_with_edits(root.path(), "两个连接", false).unwrap();
    reader.append("live:0", 0., 1., "旧字").unwrap();
    let old = reader.reference_snapshot().unwrap();
    let writer = MeetingStore::open(reader.directory()).unwrap();
    let count = |s: &lc_meetings::meeting_reference::MeetingReference| {
        s.search(&["新字".into()], 0, 8).unwrap()["matches"].clone()
    };
    writer.edit_text(edit(1, 0, 0, "旧字", "新字")).unwrap();
    let corrected = reader.reference_snapshot().unwrap();
    assert_eq!(count(&corrected), 1);
    writer.edit_text(undo(1, 1)).unwrap();
    assert_eq!(count(&reader.reference_snapshot().unwrap()), 0);
    writer.edit_text(edit(1, 2, 0, "旧字", "新字")).unwrap();
    writer.append("live:1", 1., 2., "新字").unwrap();
    assert_eq!(count(&reader.reference_snapshot().unwrap()), 2);
    assert_eq!(count(&old), 0);
    assert_eq!(count(&corrected), 1);
}

#[test]
fn same_id_edit_invalidates_pending_summary_and_cross_connection_exports() {
    let dir = TestDir::new();
    let store = MeetingStore::create_with_edits(dir.path(), "内容检查", false).unwrap();
    let stale = store.append("a", 0., 1., "预算十万").unwrap().unwrap();
    let other = MeetingStore::open(store.directory()).unwrap();
    other.edit_text(edit(1, 0, 2, "十", "一")).unwrap();
    assert!(store.save_summary(&[stale], "过期", "mock").is_err());
    assert_eq!(store.metadata().unwrap().summary_cursor, 0);
    let fresh = store.entries(0, None).unwrap();
    other.append("b", 1., 2., "后续").unwrap();
    store.save_summary(&fresh, "最新", "mock").unwrap();
    store.read_for_open().unwrap();
    let text = fs::read_to_string(store.directory().join("transcript.md")).unwrap();
    assert!(text.contains("预算一万") && !text.contains("预算十万"));
    assert_eq!(text.matches("后续").count(), 1);
}
