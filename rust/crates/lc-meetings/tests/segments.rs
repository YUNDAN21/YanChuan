mod common;
use common::TestDir;
use lc_meetings::{
    MeetingError, MeetingStore,
    store::{
        EditAction, RecognizedText, SegmentAction as Action, SegmentEdit, SegmentSpeaker as Who,
        TextEdit, TurnSource, VoiceLabel,
    },
};

fn fixture(root: &TestDir) -> MeetingStore {
    let store = MeetingStore::create_with_edits(root.path(), "手动分段", false).unwrap();
    store.enable_speakers(vec![]).unwrap();
    for (i, text) in ["开始。", "方案😀。可以。", "下一项。", "现场。"]
        .iter()
        .enumerate()
    {
        let (lane, source) = if i == 3 {
            ("mic", TurnSource::Microphone)
        } else {
            ("system", TurnSource::System)
        };
        store
            .append_recognition(
                &format!("live:{lane}:{i}"),
                3. * i as f64,
                3. * (i + 1) as f64,
                RecognizedText {
                    text,
                    original: Some("自动转写"),
                    speaker: Some(1),
                }
                .with_first_pass(Some("第一遍"))
                .with_source(Some(source)),
                None,
            )
            .unwrap();
    }
    store.set_status("ended", true).unwrap();
    store
}
fn request(store: &MeetingStore, id: i64, action: Action) -> SegmentEdit {
    SegmentEdit {
        entry_id: id,
        revision: store.review_text(id).unwrap().state.revision,
        layout: store.segment_info().unwrap().revision,
        speakers: store.speakers().unwrap().map(|s| s.settings.revision),
        action,
    }
}
fn edit(store: &MeetingStore, id: i64, action: Action) -> lc_meetings::Result<()> {
    store.edit_segments_with(request(store, id, action), |_, _| Ok(()))
}
fn split() -> Action {
    Action::Split {
        offset: 5,
        at: 4.42,
        left: Who::Name { name: "甲".into() },
        right: Who::Name { name: "乙".into() },
    }
}
fn ids(store: &MeetingStore) -> Vec<i64> {
    store
        .entries(0, None)
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect()
}

#[test]
fn split_preserves_ids_and_pins_names_across_review() {
    let root = TestDir::new();
    let store = fixture(&root);
    let original = store.reference_snapshot().unwrap();
    let before = request(&store, 2, split());
    edit(&store, 2, split()).unwrap();
    assert!(store.edit_segments_with(before, |_, _| Ok(())).is_err());
    assert_eq!(ids(&store), [1, 2, 5, 3, 4]);
    let rows = store.entries(1, Some(3)).unwrap();
    assert_eq!(rows[0].text, "方案😀。");
    assert_eq!(rows[1].text, "可以。");
    assert_eq!(rows[0].end_seconds, rows[1].start_seconds);
    assert_eq!(rows[1].end_seconds, 6.);
    assert_eq!(store.reference_snapshot().unwrap().through_entry, 5);
    assert_eq!(original.through_entry, 4);
    assert!(store.append("extra", 13., 14., "追加").is_err());
    let s = store.speakers().unwrap().unwrap();
    assert_eq!(s.sources[&5], TurnSource::System);
    let auto = VoiceLabel {
        group: 1,
        name: "丙".into(),
        ..Default::default()
    };
    let s = store
        .save_labels(
            s.settings.revision,
            &s.turns.keys().map(|&id| (id, auto.clone())).collect(),
            false,
            true,
        )
        .unwrap();
    assert_eq!(s.labels[&2].name, "甲");
    assert_eq!(s.labels[&5].name, "乙");
    assert!(s.labels[&5].manual && s.labels[&5].reference);
    assert!(store.segment_info().unwrap().undo.is_none());
    assert!(edit(&store, 2, Action::Undo).is_err());
    assert_eq!(rows, store.entries(1, Some(3)).unwrap());
}

#[test]
fn undo_restores_spelling_history_without_reusing_deleted_ids() {
    let root = TestDir::new();
    let store = fixture(&root);
    store
        .edit_text(TextEdit {
            entry_id: 2,
            revision: 0,
            action: EditAction::Replace {
                start_utf16: 0,
                end_utf16: 2,
                expected: "方案".into(),
                replacement: "计划".into(),
            },
        })
        .unwrap();
    let original = store.entries(0, None).unwrap();
    edit(&store, 2, split()).unwrap();
    assert!(!store.review_text(2).unwrap().state.can_undo);
    edit(&store, 5, Action::Undo).unwrap();
    let restored = store.review_text(2).unwrap();
    assert!(restored.state.can_undo);
    assert_eq!(restored.original, "自动转写");
    assert_eq!(restored.unprompted.as_deref(), Some("第一遍"));
    assert_eq!(original, store.entries(0, None).unwrap());
    store
        .edit_text(TextEdit {
            entry_id: 2,
            revision: restored.state.revision,
            action: EditAction::Undo {},
        })
        .unwrap();
    assert_eq!(store.review_text(2).unwrap().current, "方案😀。可以。");
    edit(&store, 2, split()).unwrap();
    assert_eq!(ids(&store), [1, 2, 6, 3, 4]);
    edit(
        &store,
        2,
        Action::Merge {
            next: 6,
            next_revision: 1,
            speaker: Who::Keep,
        },
    )
    .unwrap();
    assert_eq!(ids(&store), [1, 2, 3, 4]);
    assert_eq!(store.review_text(2).unwrap().current, "方案😀。可以。");
    edit(&store, 2, Action::Undo).unwrap();
    assert_eq!(ids(&store), [1, 2, 6, 3, 4]);
    assert_eq!(store.speakers().unwrap().unwrap().labels[&6].name, "乙");
}

#[test]
fn summary_ranges_and_pending_order_follow_positions() {
    let root = TestDir::new();
    let store = fixture(&root);
    let rows = store.entries(0, None).unwrap();
    store.save_summary(&rows[..2], "第一段", "model").unwrap();
    edit(&store, 2, split()).unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 3);
    assert_eq!(store.summaries().unwrap()[0].last_entry, 3);
    assert_eq!(store.pending_batch(5, 1000).unwrap(), rows[2..]);
    assert!(
        edit(
            &store,
            5,
            Action::Merge {
                next: 3,
                next_revision: 0,
                speaker: Who::Keep
            }
        )
        .is_err()
    );
    edit(&store, 2, Action::Undo).unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 2);
    store.save_summary(&rows[2..], "第二段", "model").unwrap();
    edit(&store, 2, split()).unwrap();
    let summaries = store.summaries().unwrap();
    assert_eq!((summaries[1].first_entry, summaries[1].last_entry), (4, 5));
    assert_eq!(store.metadata().unwrap().summary_cursor, 5);
    edit(&store, 2, Action::Undo).unwrap();
    assert_eq!(store.summaries().unwrap()[1].first_entry, 3);
    edit(
        &store,
        1,
        Action::Merge {
            next: 2,
            next_revision: store.review_text(2).unwrap().state.revision,
            speaker: Who::Keep,
        },
    )
    .unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 3);
    edit(&store, 1, Action::Undo).unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 4);
}

#[test]
fn illegal_boundaries_and_failed_companion_commit_leave_no_changes() {
    let root = TestDir::new();
    let store = fixture(&root);
    let rows = store.entries(0, None).unwrap();
    for (offset, at) in [(0, 4.), (3, 4.), (5, 6.), (5, f64::NAN), (8, 5.)] {
        assert!(
            edit(
                &store,
                2,
                Action::Split {
                    offset,
                    at,
                    left: Who::Keep,
                    right: Who::Unknown
                }
            )
            .is_err()
        );
    }
    for (from, next) in [(1, 3), (3, 4)] {
        assert!(
            edit(
                &store,
                from,
                Action::Merge {
                    next,
                    next_revision: 0,
                    speaker: Who::Keep
                }
            )
            .is_err()
        );
    }
    assert!(
        store
            .edit_segments_with(request(&store, 2, split()), |_, _| Err(
                MeetingError::request_failed("rollback")
            ))
            .is_err()
    );
    assert_eq!(store.entries(0, None).unwrap(), rows);
    assert_eq!(store.segment_info().unwrap().revision, 0);
    assert_eq!(store.speakers().unwrap().unwrap().settings.revision, 0);
}

#[test]
fn anonymous_meeting_without_audio_can_split_but_not_while_recording() {
    let root = TestDir::new();
    let store = MeetingStore::create_with_edits(root.path(), "文本", false).unwrap();
    store.append("live:1", 0., 4., "甲。乙。").unwrap();
    let action = Action::Split {
        offset: 2,
        at: 2.,
        left: Who::Keep,
        right: Who::Unknown,
    };
    assert!(edit(&store, 1, action.clone()).is_err());
    store.set_status("ended", true).unwrap();
    edit(&store, 1, action).unwrap();
    assert_eq!(ids(&store), [1, 2]);
    let rows = store.pending_batch(2, 100).unwrap();
    store.save_summary(&rows, "全部", "model").unwrap();
    assert_eq!(store.metadata().unwrap().summary_cursor, 2);
    assert!(edit(&store, 1, Action::Undo).is_err());
}

#[test]
fn split_and_merge_an_unnamed_review_group_keep_other_associations() {
    let root = TestDir::new();
    let store = fixture(&root);
    let labels = (1..=4)
        .map(|id| {
            (
                id,
                VoiceLabel {
                    group: id as u32,
                    ..Default::default()
                },
            )
        })
        .collect();
    store.save_labels(0, &labels, false, true).unwrap();
    let reviewed = store.speakers().unwrap().unwrap();
    let original = reviewed.effective_group(2);
    let other = reviewed.effective_group(1);
    edit(
        &store,
        2,
        Action::Split {
            offset: 5,
            at: 4.5,
            left: Who::Review { anchor: 1 },
            right: Who::Review { anchor: 2 },
        },
    )
    .unwrap();
    let s = store.speakers().unwrap().unwrap();
    assert_eq!(s.effective_group(2), other);
    assert_eq!(s.effective_group(5), original);
    edit(
        &store,
        2,
        Action::Merge {
            next: 5,
            next_revision: 1,
            speaker: Who::Review { anchor: 5 },
        },
    )
    .unwrap();
    let s = store.speakers().unwrap().unwrap();
    assert_eq!(s.effective_group(2), original);
    assert_eq!(s.effective_group(1), other);
    assert!(!s.settings.review_links.contains_key(&2));
}
