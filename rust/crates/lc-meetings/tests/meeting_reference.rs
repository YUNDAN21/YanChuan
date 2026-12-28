mod common;
#[path = "support/golden.rs"]
mod golden;

use lc_meetings::meeting_reference::MeetingReference;
use lc_meetings::{MeetingStore, TranscriptEntry};
use lc_pycompat::{JsonOptions, json_dumps};
use serde_json::Value;
use std::sync::Arc;

fn dump(value: &Value) -> String {
    json_dumps(
        value,
        JsonOptions {
            ensure_ascii: false,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn reference_matches_python_fixture_bytes() {
    let fixture = golden::load("lc-meetings", "reference.json");
    for c in fixture["cases"].as_array().unwrap() {
        let entries: Vec<TranscriptEntry> = serde_json::from_value(c["entries"].clone()).unwrap();
        let r = MeetingReference::new(
            c["meeting_id"].as_str().unwrap(),
            c["title"].as_str().unwrap(),
            &entries,
        );
        assert_eq!(
            r.overview().as_bytes(),
            c["overview_json"].as_str().unwrap().as_bytes()
        );
        assert_eq!(
            dump(&r.directory(0, 8).unwrap()).as_bytes(),
            c["directory_json"].as_str().unwrap().as_bytes()
        );
        assert_eq!(
            dump(&r.read(0, 1).unwrap()).as_bytes(),
            c["read_json"].as_str().unwrap().as_bytes()
        );
        for q in c["searches"].as_array().unwrap() {
            let terms: Vec<String> = serde_json::from_value(q["terms"].clone()).unwrap();
            let value = r
                .search(
                    &terms,
                    q["cursor"].as_u64().unwrap() as usize,
                    q["limit"].as_u64().unwrap() as usize,
                )
                .unwrap();
            assert_eq!(
                dump(&value).as_bytes(),
                q["result_json"].as_str().unwrap().as_bytes()
            );
        }
    }
}

#[test]
fn test_reference_paging_unicode_search_and_boundary_preserve_exact_original() {
    let text = format!("{}部署日期{}", "甲".repeat(598), "乙".repeat(700));
    let source = MeetingReference::new(
        "m",
        "title",
        &[
            TranscriptEntry {
                id: 1,
                source_key: "a".into(),
                start_seconds: 0.,
                end_seconds: 20.,
                text: text.clone(),
            },
            TranscriptEntry {
                id: 2,
                source_key: "b".into(),
                start_seconds: 30.,
                end_seconds: 40.,
                text: "ＦＯＯ foo 日本語".into(),
            },
        ],
    );
    assert_eq!(
        source
            .chunks
            .iter()
            .filter(|c| c.entry_id == 1)
            .map(|c| c.text.as_str())
            .collect::<String>(),
        text
    );
    assert_eq!(
        source.search(&["部署日期".into()], 0, 8).unwrap()["items"][0]["id"],
        0
    );
    assert_eq!(
        source.search(&["FOO".into()], 0, 8).unwrap()["items"][0]["entry_id"],
        2
    );
    assert_eq!(
        source.search(&["日本語".into()], 0, 8).unwrap()["matches"],
        1
    );
    assert_eq!(source.read(0, 1).unwrap()["next"], 1);
    assert!(
        source.directory(0, 8).unwrap()["items"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 80
    );
    assert_eq!(
        source.search(&["不存在".into()], 0, 8).unwrap()["matches"],
        0
    );
    assert!(source.search(&[], 0, 8).is_err());
    assert!(source.search(&vec!["a".to_owned(); 9], 0, 8).is_err());
    assert!(source.read(0, 1000).is_err());
}

#[test]
fn test_snapshot_remains_stable_after_append_and_rename() {
    let dir = common::TestDir::new();
    let store = MeetingStore::create(dir.path(), "snapshot").unwrap();
    store.append("a", 0., 1., "原始内容").unwrap();
    let source = store.reference_snapshot().unwrap();
    assert!(Arc::ptr_eq(&source, &store.reference_snapshot().unwrap()));
    store.append("b", 1., 2., "后来追加").unwrap();
    let second = store.reference_snapshot().unwrap();
    assert_eq!(source.chunks.len(), 1);
    assert_eq!(second.chunks.len(), 2);
    assert!(!Arc::ptr_eq(&source, &second));
    // Changes unrelated to confirmed transcript/title keep the cached snapshot.
    let entries = store.entries(0, None).unwrap();
    store.save_summary(&entries, "摘要", "fixture").unwrap();
    assert!(Arc::ptr_eq(&second, &store.reference_snapshot().unwrap()));
    store.rename("新标题").unwrap();
    let renamed = store.reference_snapshot().unwrap();
    assert_eq!(renamed.title, "新标题");
    assert_eq!(second.title, "snapshot");
    assert!(!Arc::ptr_eq(&second, &renamed));
}

#[test]
fn searches_only_claim_matches_starting_in_the_current_chunk() {
    for offset in [598, 600, 620] {
        let text = format!("{}ＦＯＯe\u{301}", "甲".repeat(offset));
        let entry = TranscriptEntry {
            id: 1,
            source_key: "a".into(),
            start_seconds: 0.,
            end_seconds: 1.,
            text,
        };
        let reference = MeetingReference::new("m", "t", &[entry]);
        let result = reference.search(&["fooé".into()], 0, 8).unwrap();
        assert_eq!(result["matches"], 1);
        assert_eq!(result["items"][0]["id"], offset / 600);
    }
}
