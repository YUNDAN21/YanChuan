mod support;

use lc_meetings::{MeetingStore, chat::ChatHistory};
use lc_service::notes::NotesService;
use serde_json::{Value, json};
use support::Scratch;

fn call(service: &NotesService, action: &str, params: Value) -> Value {
    service.call(action, params.as_object().unwrap()).unwrap()
}

fn seed(root: &Scratch, title: &str, question: &str, answer: &str) -> MeetingStore {
    let store = MeetingStore::create(&root.path().join("data/meetings"), title).unwrap();
    store.append("a", 0.0, 2.0, "测试").unwrap();
    let history = ChatHistory::open(store.directory()).unwrap();
    history.begin("req", question, "model", 1).unwrap();
    history.finish("req", "completed", answer, "").unwrap();
    history.close().unwrap();
    store
}

#[test]
fn test_note_source_bound_to_explicit_meeting_and_survives_deletion() {
    let root = Scratch::new();
    let first = seed(&root, "第一场", "什么是公式？", "公式 $x^2$\n\n$$\ny=1\n$$");
    let second = seed(&root, "第二场", "另一问题", "另一回答");
    let first_id = first.metadata().unwrap().id;
    let notes = NotesService::new(root.path());
    let params = json!({"meeting_id":first_id,"request_id":"req"});
    let note = call(&notes, "from_chat", params.clone());
    let group = &note["group_id"];
    let groups = call(&notes, "groups", json!({}));
    assert_eq!(groups[0]["meeting_id"], first_id);
    assert_eq!(groups[0]["title"], "第一场");
    assert_eq!(note["content"], "公式 $x^2$\n\n$$\ny=1\n$$");
    call(
        &notes,
        "group.rename",
        json!({"group_id":group,"title":"我的整理"}),
    );
    assert_eq!(
        call(&notes, "meeting_group", json!({"meeting_id":first_id}))["title"],
        "我的整理"
    );
    assert_eq!(call(&notes, "from_chat", params.clone()), note);
    call(
        &notes,
        "update",
        json!({"note_id":note["id"],"title":"保存的公式","content":"自己整理"}),
    );
    assert_eq!(call(&notes, "from_chat", params)["content"], "自己整理");
    assert_eq!(first.metadata().unwrap().summary_cursor, 0);
    assert_eq!(second.metadata().unwrap().summary_cursor, 0);
    let error = notes
        .call(
            "from_chat",
            json!({"meeting_id":first_id,"request_id":"unknown"})
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
    assert_eq!(error.message, "该回答尚未完成或不存在");
    first.close().unwrap();
    std::fs::remove_dir_all(first.directory()).unwrap();
    assert_eq!(
        call(&notes, "list", json!({"group_id":group}))[0]["content"],
        "自己整理"
    );
    second.close().unwrap();
}

#[test]
fn test_unfinished_answer_does_not_create_note_or_group() {
    let root = Scratch::new();
    let store = seed(&root, "尚未完成", "问题", "回答");
    let history = ChatHistory::open(store.directory()).unwrap();
    history.begin("pending", "尚在回答", "model", 1).unwrap();
    history.close().unwrap();
    let notes = NotesService::new(root.path());
    let error = notes
        .call(
            "from_chat",
            json!({"meeting_id":store.metadata().unwrap().id,"request_id":"pending"})
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
    assert_eq!(error.message, "该回答尚未完成或不存在");
    assert_eq!(call(&notes, "groups", json!({})), json!([]));
    store.close().unwrap();
}

#[test]
fn test_standalone_notes_with_no_meeting() {
    let root = Scratch::new();
    let notes = NotesService::new(root.path());
    let group = call(&notes, "group.create", json!({"title":"独立笔记"}));
    let note = call(
        &notes,
        "create",
        json!({"group_id":group["id"],"title":"手动","content":"正文"}),
    );
    let default_note = call(&notes, "create", json!({"group_id":group["id"]}));
    assert_eq!(default_note["title"], "新笔记");
    assert_eq!(default_note["content"], "");
    call(
        &notes,
        "group.rename",
        json!({"group_id":group["id"],"title":"已改名"}),
    );
    assert_eq!(call(&notes, "groups", json!({}))[0]["title"], "已改名");
    assert_eq!(call(&notes, "delete", json!({"note_id":note["id"]})), true);
    assert_eq!(
        call(&notes, "group.delete", json!({"group_id":group["id"]})),
        true
    );
    assert_eq!(call(&notes, "groups", json!({})), json!([]));
}

#[test]
fn note_titles_match_python_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/step3/note_titles.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let root = Scratch::new();
        let store = seed(
            &root,
            fixture["parameters"]["meeting_title"].as_str().unwrap(),
            case["question"].as_str().unwrap(),
            case["answer"].as_str().unwrap(),
        );
        let note = call(
            &NotesService::new(root.path()),
            "from_chat",
            json!({"meeting_id":store.metadata().unwrap().id,"request_id":"req"}),
        );
        assert_eq!(note["title"], case["title"]);
        assert_eq!(note["content"], case["content"]);
        store.close().unwrap();
    }
}

#[test]
fn note_validation_follows_python_binding_and_storage_order() {
    let root = Scratch::new();
    let notes = NotesService::new(root.path());
    for (action, params, expected) in [
        (
            "create",
            json!({"group_id":[],"title":null,"content":null}),
            "名称须为非空单行文字",
        ),
        (
            "create",
            json!({"group_id":[],"title":"有效","content":null}),
            "笔记正文须为文字",
        ),
        (
            "create",
            json!({"group_id":[],"title":"有效"}),
            "Error binding parameter 1: type 'list' is not supported",
        ),
        (
            "group.rename",
            json!({"group_id":"missing","title":null}),
            "笔记分组不存在",
        ),
        (
            "update",
            json!({"note_id":"missing","title":"有效","content":null}),
            "笔记正文须为文字",
        ),
        (
            "from_chat",
            json!({"meeting_id":"missing","request_id":"req"}),
            "来源会议不存在",
        ),
        (
            "group.rename",
            json!({}),
            "NotesService.rename_group() missing 2 required positional arguments: 'group_id' and 'title'",
        ),
    ] {
        assert_eq!(
            notes
                .call(action, params.as_object().unwrap())
                .unwrap_err()
                .message,
            expected
        );
    }
}

#[test]
fn sidebar_projects_only_titles_in_one_call() {
    let root = Scratch::new();
    let notes = NotesService::new(root.path());
    for i in 0..100 {
        let group = call(&notes, "group.create", json!({"title":format!("分组{i}")}));
        call(
            &notes,
            "create",
            json!({"group_id":group["id"],"title":"题目","content":"文".repeat(4096)}),
        );
    }
    let tree = call(&notes, "tree", json!({}));
    assert_eq!(tree.as_array().unwrap().len(), 100);
    assert!(!tree.to_string().contains("content"));
    assert!(tree.to_string().len() < 20000);
}
