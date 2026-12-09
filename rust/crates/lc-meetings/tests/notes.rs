use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::thread;

use lc_meetings::MeetingStore;
use lc_meetings::deletion::delete_meeting;
use lc_meetings::notes::NoteStore;
use rusqlite::Connection;
use uuid::Uuid;

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("lc-notes-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn test_notes_groups_crud_and_restart() {
    let directory = TestDirectory::new();
    let path = directory.0.join("notebook").join("notes.sqlite3");
    let store = NoteStore::open(&path).unwrap();
    let group = store.create_group("  笔记组  ", Some("meeting-a")).unwrap();
    assert_eq!(group.title, "笔记组");
    assert_eq!(
        store.create_group("重复", Some("meeting-a")).unwrap(),
        group
    );
    let other = store.create_group("手动组", None).unwrap();
    let note = store
        .create(&group.id, "原名", "# 正文\n\n$x^2$", None)
        .unwrap();
    assert_eq!(note.content, "# 正文\n\n$x^2$");
    let edited = store.update(&note.id, "新名", "编辑后的正文").unwrap();
    let renamed = store.rename_group(&group.id, "组新名").unwrap();
    assert!(store.list(&other.id).unwrap().is_empty());
    store.close().unwrap();
    assert_eq!(
        store.get(&note.id).unwrap_err().message,
        "Cannot operate on a closed database."
    );

    let store = NoteStore::open(&path).unwrap();
    assert_eq!(store.get(&note.id).unwrap(), edited);
    assert_eq!(
        (edited.title.as_str(), edited.content.as_str()),
        ("新名", "编辑后的正文")
    );
    let groups = store.groups().unwrap();
    let updated = groups.iter().find(|item| item.id == group.id).unwrap();
    assert_eq!(updated.title, renamed.title);
    assert_eq!(updated.title, "组新名");
    assert_eq!(updated.note_count, 1);
    assert_eq!(updated.updated_at, renamed.updated_at);

    store.delete(&note.id).unwrap();
    assert_eq!(store.get(&note.id).unwrap_err().message, "笔记不存在");
    let after_delete = store
        .groups()
        .unwrap()
        .into_iter()
        .find(|item| item.id == group.id)
        .unwrap();
    assert_eq!(after_delete.updated_at, renamed.updated_at);
    assert_eq!(after_delete.note_count, 0);
    let remaining = store.create(&group.id, "新笔记", "", None).unwrap();
    store.delete_group(&group.id).unwrap();
    assert_eq!(store.get(&remaining.id).unwrap_err().message, "笔记不存在");
    assert_eq!(store.groups().unwrap()[0].id, other.id);
    store.close().unwrap();
}

#[test]
fn test_source_dedup_preserves_edits_and_validation() {
    let directory = TestDirectory::new();
    let store = NoteStore::open(&directory.0.join("notes.sqlite3")).unwrap();
    let group = store.create_group("会议", None).unwrap();
    let note = store
        .create(&group.id, "来源", "回答", Some("request"))
        .unwrap();
    let edited = store.update(&note.id, "自己的标题", "自己的编辑").unwrap();
    let group_after_edit = store.groups().unwrap().remove(0);
    assert_eq!(group_after_edit.updated_at, edited.updated_at);
    assert_eq!(
        store
            .create(&group.id, "重复", "覆盖", Some("request"))
            .unwrap(),
        edited
    );
    assert_eq!(store.groups().unwrap(), [group_after_edit]);
    assert_eq!(store.list(&group.id).unwrap().len(), 1);
    for invalid in ["", " ", "a\nb", "a\r", "\u{001c}\u{3000}"] {
        let error = store.update(&note.id, invalid, "不会保存").unwrap_err();
        assert_eq!(error.code, "request_failed");
        assert_eq!(error.message, "名称须为非空单行文字");
    }
    assert_eq!(store.get(&note.id).unwrap(), edited);
    assert_eq!(
        store
            .create("missing", "新笔记", "", None)
            .unwrap_err()
            .message,
        "笔记分组不存在"
    );
    assert_eq!(
        store.rename_group("missing", "").unwrap_err().message,
        "笔记分组不存在"
    );
    assert_eq!(
        store.create("missing", "", "", None).unwrap_err().message,
        "名称须为非空单行文字"
    );

    let first = store.create(&group.id, "无来源", "", None).unwrap();
    let second = store.create(&group.id, "无来源", "", None).unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(store.list(&group.id).unwrap().len(), 3);
    store.close().unwrap();
}

#[test]
fn deleting_a_meeting_preserves_its_notebook_and_notes() {
    let directory = TestDirectory::new();
    let root = directory.0.join("meetings");
    let meeting = MeetingStore::create(&root, "会议").unwrap();
    let id = meeting.metadata().unwrap().id;
    let path = directory.0.join("notes.sqlite3");
    let store = NoteStore::open(&path).unwrap();
    let group = store.create_group("会议", Some(&id)).unwrap();
    let note = store
        .create(&group.id, "来源", "原回答", Some("request"))
        .unwrap();
    store.close().unwrap();
    meeting.close().unwrap();
    assert_eq!(delete_meeting(&root, meeting.directory()).unwrap().id, id);
    assert!(!meeting.directory().exists());

    let reopened = NoteStore::open(&path).unwrap();
    assert_eq!(reopened.get(&note.id).unwrap(), note);
    assert_eq!(
        reopened.groups().unwrap()[0].meeting_id.as_deref(),
        Some(id.as_str())
    );
}

#[test]
fn concurrent_connections_reuse_same_meeting_group_and_source() {
    let directory = TestDirectory::new();
    let path = directory.0.join("notes.sqlite3");
    let left = NoteStore::open(&path).unwrap();
    let right = NoteStore::open(&path).unwrap();
    let start = Barrier::new(2);
    let create = |store: &NoteStore| {
        start.wait();
        let group = store.create_group("会议", Some("one-meeting"));
        start.wait();
        store
            .create(&group.unwrap().id, "问题", "回答", Some("one-request"))
            .unwrap()
    };
    thread::scope(|scope| {
        let first = scope.spawn(|| create(&left));
        let second = create(&right);
        assert_eq!(first.join().unwrap(), second);
    });
    let groups = left.groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].note_count, 1);
}

type SchemaRow = (String, String, String, Option<String>);

fn schema(path: &Path) -> Vec<SchemaRow> {
    let db = Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT type,name,tbl_name,sql FROM sqlite_master ORDER BY type,name")
        .unwrap();
    statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn sqlite_master_matches_python_and_notes_round_trip() {
    let directory = TestDirectory::new();
    let fixture = std::env::var_os("LC_F3_NOTES_FIXTURE_DIR").map(PathBuf::from);
    let rust_path = fixture
        .as_ref()
        .unwrap_or(&directory.0)
        .join("rust-notes.sqlite3");
    let rust_store = NoteStore::open(&rust_path).unwrap();
    let group = rust_store
        .create_group("Rust 分组", Some("rust-meeting"))
        .unwrap();
    rust_store
        .create(&group.id, "Rust 标题", "Rust 正文", Some("rust-request"))
        .unwrap();
    rust_store.close().unwrap();

    if let Some(fixture) = fixture {
        let python_path = fixture.join("notes.sqlite3");
        assert!(
            python_path.is_file(),
            "expected Python-created notes fixture"
        );
        let python_schema = schema(&python_path);
        assert_eq!(schema(&rust_path), python_schema);

        let python_store = NoteStore::open(&python_path).unwrap();
        let group = python_store
            .create_group("复用 Python 分组", Some("python-meeting"))
            .unwrap();
        assert_eq!(group.title, "Python 分组");
        let notes = python_store.list(&group.id).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].content, "Python 正文\n\n$x^2$");
        assert_eq!(
            notes[0].source_request_id.as_deref(),
            Some("python-request")
        );
        let edited = python_store
            .update(&notes[0].id, "Rust 编辑", "Rust 修改原回答\n下一行")
            .unwrap();
        assert_eq!(
            python_store
                .create(&group.id, "重复", "不能覆盖", Some("python-request"))
                .unwrap(),
            edited
        );
        python_store
            .create(&group.id, "Rust 新建", "Rust 补充内容", None)
            .unwrap();
        python_store.close().unwrap();
        assert_eq!(schema(&python_path), python_schema);
    } else {
        let schema = schema(&rust_path);
        assert_eq!(schema.iter().filter(|row| row.0 == "table").count(), 2);
        assert_eq!(schema.iter().filter(|row| row.0 == "index").count(), 4);
    }
}
