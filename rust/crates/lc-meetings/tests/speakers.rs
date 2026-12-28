mod common;
use common::TestDir;
use lc_meetings::{
    MeetingStore,
    store::{RecognizedText, SpeakerEdit},
};
use std::fs;

fn add(s: &MeetingStore, id: u32, group: u32) {
    let text = format!("第{id}句。");
    s.append_recognition(
        &format!("live:{id}"),
        id as f64,
        0.9 + id as f64,
        RecognizedText {
            text: &text,
            original: Some("原句。"),
            speaker: Some(group),
        },
        None,
    )
    .unwrap();
}

#[test]
fn unbinding_after_review_keeps_the_reviewed_groups_across_reopen() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "解除绑定").unwrap();
    store
        .enable_speakers(vec!["甲".into(), "乙".into()])
        .unwrap();
    add(&store, 1, 1);
    add(&store, 2, 2);
    let mut edit = store.speakers().unwrap().unwrap().settings;
    edit.bindings.insert(1, "甲".into());
    edit.overrides.insert(2, 1);
    let saved = store.update_speakers(edit).unwrap();
    let label = VoiceLabel {
        group: 2,
        name: "乙".into(),
        ..Default::default()
    };
    let labels = [(1, label.clone()), (2, label)].into();
    let reviewed = store
        .save_labels(saved.settings.revision, &labels, false, true)
        .unwrap();
    assert_eq!(reviewed.effective_group(1), Some((false, 1)));
    assert_eq!(reviewed.effective_group(2), Some((false, 1)));
    assert_eq!(
        store.content("transcript").unwrap().matches("甲：").count(),
        2
    );
    let mut edit = reviewed.settings;
    edit.participants = vec!["乙".into()];
    assert!(store.update_speakers(edit.clone()).is_err());
    edit.bindings.clear();
    edit.overrides.clear();
    let restored = store.update_speakers(edit).unwrap();
    assert_eq!(restored.effective_group(1), Some((true, 2)));
    assert_eq!(restored.effective_group(2), Some((true, 2)));
    store.close().unwrap();
    let disk = fs::read_to_string(store.directory().join("transcript.md")).unwrap();
    assert_eq!(disk.matches("乙：").count(), 2);
    assert!(!disk.contains("甲"));
    let reopened = MeetingStore::open(store.directory()).unwrap();
    assert_eq!(reopened.speakers().unwrap().unwrap(), restored);
    reopened.close().unwrap();
}

#[test]
fn cached_review_leaves_missing_rows_and_their_restore_values_intact() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "局部缓存").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for (n, g) in [1, 1, 2, 2].into_iter().enumerate() {
        add(&store, n as u32 + 1, g);
    }
    let old = VoiceLabel {
        group: 1,
        name: "甲".into(),
        ..Default::default()
    };
    assert!(store.save_live_label(0, 1, &old).unwrap());
    let human = VoiceLabel {
        manual: true,
        name: "乙".into(),
        ..old.clone()
    };
    let mut edit = store
        .save_labels(0, &[(1, human)].into(), true, true)
        .unwrap()
        .settings;
    edit.overrides.insert(2, 2);
    let before = store.update_speakers(edit).unwrap();
    let cached = [(
        3,
        VoiceLabel {
            group: 2,
            ..Default::default()
        },
    )]
    .into();
    assert!(store.save_cached_labels(2, &Default::default()).is_err());
    assert!(store.save_labels(2, &cached, false, true).is_err());
    let after = store.save_cached_labels(2, &cached).unwrap();
    assert_eq!(after.labels[&1], before.labels[&1]);
    assert!(!after.labels.contains_key(&4));
    assert_eq!(after.effective_group(2), Some((false, 2)));
    assert_eq!(after.effective_group(3), Some((true, 2)));
    assert_eq!(after.effective_group(4), Some((false, 2)));
    let reset = store
        .save_labels(3, &[(1, VoiceLabel::default())].into(), true, true)
        .unwrap();
    assert_eq!(reset.labels[&1], old);
    store.close().unwrap();
}

#[test]
fn roster_change_filters_existing_live_and_saved_automatic_names_but_keeps_manual_names() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "名单").unwrap();
    store.enable_speakers(vec![]).unwrap();
    let auto = VoiceLabel {
        group: 1,
        name: "甲".into(),
        ..Default::default()
    };
    for id in 1..=3 {
        add(&store, id, 1);
        let mut label = auto.clone();
        if id == 3 {
            label.suggestion = std::mem::take(&mut label.name);
        }
        assert!(store.save_live_label(0, id.into(), &label).unwrap());
    }
    store.set_status("ended", true).unwrap();
    let disk = || fs::read_to_string(store.directory().join("transcript.md")).unwrap();
    assert_eq!(disk().matches("甲：").count(), 2);
    let manual = VoiceLabel {
        name: "丙".into(),
        manual: true,
        ..auto.clone()
    };
    let mut edit = store
        .save_labels(0, &[(1, manual)].into(), true, true)
        .unwrap()
        .settings;
    edit.participants = vec!["乙".into()];
    let state = store.update_speakers(edit).unwrap();
    assert_eq!(state.labels[&1].name, "丙");
    assert!(state.labels[&2].name.is_empty());
    assert!(state.labels[&3].suggestion.is_empty());
    assert!(!disk().contains("甲"));
    let restored = store
        .save_labels(2, &[(1, VoiceLabel::default())].into(), true, true)
        .unwrap();
    assert!(restored.labels[&1].name.is_empty());
    store.close().unwrap();
    let again = MeetingStore::open(store.directory()).unwrap();
    assert_eq!(again.speakers().unwrap().unwrap(), restored);
    assert!(!again.content("transcript").unwrap().contains("甲"));
    again.close().unwrap();
}

#[test]
fn manual_labels_follow_regrouping_and_restore_latest_automatic_result() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "讨论").unwrap();
    store.enable_speakers(vec![]).unwrap();
    add(&store, 1, 1);
    let id = store.entries(0, None).unwrap()[0].id;
    let manual = VoiceLabel {
        group: 1,
        name: "甲".into(),
        manual: true,
        reference: true,
        ..Default::default()
    };
    let auto = VoiceLabel {
        group: 3,
        suggestion: "乙".into(),
        ..Default::default()
    };
    let save = |rev, l, human| store.save_labels(rev, &[(id, l)].into(), human, true);
    save(0, manual, true).unwrap();
    assert!(save(0, auto.clone(), false).is_err());
    let updated = save(1, auto, false).unwrap();
    assert_eq!(updated.labels[&id].group, 3);
    assert!(updated.labels[&id].reference && updated.labels[&id].reviewed);
    assert!(store.content("transcript").unwrap().contains("甲："));
    let restored = save(2, VoiceLabel::default(), true).unwrap();
    assert_eq!(restored.labels[&id].suggestion, "乙");
    let text = store.content("transcript").unwrap();
    assert!(!text.contains("乙") && text.contains("发言人 3："));
    assert_eq!(store.entries(0, None).unwrap()[0].text, "第1句。");
}

#[test]
fn names_follow_one_group_on_append_rebind_unbind_reopen_and_export() {
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "会议").unwrap();
    store
        .enable_speakers(vec!["甲方".into(), "乙方".into(), "旁听".into()])
        .unwrap();
    for (i, group) in [1, 2, 1, 0].into_iter().enumerate() {
        add(&store, i as u32 + 1, group);
    }
    let mut edit = store.speakers().unwrap().unwrap().settings;
    edit.bindings.insert(1, "甲方".into());
    edit.bindings.insert(2, "乙方".into());
    let mut second = store.update_speakers(edit.clone()).unwrap().settings;
    assert!(store.update_speakers(edit).is_err());
    add(&store, 5, 1);
    add(&store, 5, 2);
    let dir = store.directory().to_owned();
    let export = || {
        fs::read_to_string(dir.join("transcript.md"))
            .unwrap()
            .replace("\r\n", "\n")
    };
    let first = export();
    assert_eq!(first.matches("甲方：").count(), 3);
    assert!(first.contains("乙方：第2句") && first.contains("未区分：第4句"));
    assert!(!first.contains("旁听"));
    assert_eq!(first, store.content("transcript").unwrap());
    assert!(!store.context_snapshot().unwrap().content.contains("甲方"));
    assert_eq!(store.corrections().unwrap().len(), 5);
    let raw = store.entries(0, None).unwrap();
    second.bindings.insert(1, "乙方".into());
    second.bindings.remove(&2);
    second.overrides.insert(raw[2].id, 2);
    let third = store.update_speakers(second).unwrap();
    assert_eq!(export().matches("乙方：").count(), 2);
    assert!(export().contains("发言人 2：第3句"));
    assert!(export().contains("发言人 2：第2句"));
    assert!(!export().contains("甲方"));
    store.close().unwrap();
    let reopened = MeetingStore::open(&dir).unwrap();
    assert_eq!(reopened.speakers().unwrap().unwrap(), third);
    let mut edit = third.settings;
    edit.bindings.clear();
    edit.overrides.clear();
    reopened.update_speakers(edit).unwrap();
    reopened.export().unwrap();
    assert_eq!(export().matches("发言人 1：").count(), 3);
    assert_eq!(reopened.read_for_open().unwrap().1, raw);
    assert_eq!(reopened.metadata().unwrap().summary_cursor, 0);
    assert_eq!(reopened.corrections().unwrap().len(), 5);
    assert!(
        reopened
            .pending_batch(5, 10000)
            .unwrap()
            .iter()
            .all(|e| !e.text.contains("发言人"))
    );
    reopened.close().unwrap();
}

#[test]
fn old_meetings_and_invalid_edits_are_unchanged() {
    let root = TestDir::new();
    let old = MeetingStore::create(root.path(), "旧会议").unwrap();
    old.append("old", 0., 1., "过去的发言").unwrap();
    let prior = old.content("all").unwrap();
    assert!(old.speakers().unwrap().is_none());
    assert!(old.enable_speakers(vec![]).is_err());
    assert!(old.update_speakers(SpeakerEdit::default()).is_err());
    assert_eq!(prior, old.content("all").unwrap());
    old.close().unwrap();
    let store = MeetingStore::create(root.path(), "新会议").unwrap();
    for names in [
        vec!["测试".into(), "测试".into()],
        vec![" 乙".into()],
        vec!["姓名\n标题".into()],
        vec!["<name>".into()],
    ] {
        assert!(store.enable_speakers(names).is_err());
        assert!(store.speakers().unwrap().is_none());
    }
    store.enable_speakers(vec!["甲".into()]).unwrap();
    add(&store, 1, 1);
    let before = store.speakers().unwrap().unwrap();
    for (speaker, name) in [(0, "甲"), (2, "甲"), (1, "缺席"), (33, "甲")] {
        let mut draft = before.settings.clone();
        draft.bindings.insert(speaker, name.to_owned());
        assert!(store.update_speakers(draft).is_err());
    }
    for (entry, label) in [(1, 2), (99, 1), (1, 65)] {
        let mut draft = before.settings.clone();
        draft.overrides.insert(entry, label);
        assert!(store.update_speakers(draft).is_err());
    }
    assert_eq!(store.speakers().unwrap(), Some(before));
    store.close().unwrap();
}

#[test]
fn invalid_acoustic_id_rolls_back_cursor_transcript_and_original() {
    let root = TestDir::new();
    let store = MeetingStore::create_file(root.path(), "文件").unwrap();
    store.bind_file("fixture", Some(1000)).unwrap();
    store.enable_speakers(vec![]).unwrap();
    let commit = |id| {
        store.commit_recognition_window(
            0,
            0.,
            1.,
            RecognizedText {
                text: "对",
                original: Some("错"),
                speaker: Some(id),
            },
            1.,
            true,
        )
    };
    assert!(commit(40).is_err());
    assert_eq!(store.last_entry().unwrap(), 0);
    assert!(store.corrections().unwrap().is_empty());
    assert_eq!(
        store
            .metadata()
            .unwrap()
            .file_progress
            .unwrap()
            .committed_chunks,
        Some(0)
    );
    commit(3).unwrap();
    assert_eq!(store.last_entry().unwrap(), 1);
    assert_eq!(store.corrections().unwrap().len(), 1);
    assert_eq!(store.speakers().unwrap().unwrap().turns[&1], 3);
    assert!(store.metadata().unwrap().file_progress.unwrap().eof);
    store.close().unwrap();
}

#[test]
fn source_survives_reassignment_reopen_and_export_without_affecting_plain_entries() {
    use lc_meetings::store::TurnSource;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "双路").unwrap();
    store.enable_speakers(vec!["甲".into()]).unwrap();
    add(&store, 1, 1);
    assert!(store.speakers().unwrap().unwrap().sources.is_empty());
    for (n, source) in [
        TurnSource::Microphone,
        TurnSource::System,
        TurnSource::Mixed,
    ]
    .into_iter()
    .enumerate()
    {
        let trace = RecognizedText {
            text: "发言",
            original: None,
            speaker: Some(if n == 2 { 0 } else { 1 }),
        }
        .with_first_pass(None)
        .with_source(Some(source));
        store
            .append_recognition(
                &format!("live:{}", n + 2),
                2. + n as f64,
                3. + n as f64,
                trace,
                None,
            )
            .unwrap();
    }
    let mut edit = store.speakers().unwrap().unwrap().settings;
    edit.overrides.insert(4, 33);
    edit.bindings.insert(33, "甲".into());
    let saved = store.update_speakers(edit).unwrap();
    assert_eq!(saved.sources.len(), 3);
    assert_eq!(saved.sources.get(&2), Some(&TurnSource::Microphone));
    let dir = store.directory().to_owned();
    store.close().unwrap();
    let reopened = MeetingStore::open(&dir).unwrap();
    assert_eq!(reopened.speakers().unwrap().unwrap(), saved);
    let md = reopened.content("transcript").unwrap();
    assert!(
        md.contains("本机麦克风 · 发言人 1")
            && md.contains("系统声音 · 发言人 1")
            && md.contains("两路声音 · 甲")
    );
    assert!(
        !reopened
            .context_snapshot()
            .unwrap()
            .content
            .contains("两路声音")
    );
}

#[test]
fn manual_names_require_explicit_reset_before_regrouping_and_survive_other_bindings() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "手工例外").unwrap();
    store.enable_speakers(vec!["乙".into()]).unwrap();
    add(&store, 1, 1);
    add(&store, 2, 1);
    add(&store, 3, 2);
    let manual = VoiceLabel {
        group: 1,
        name: "甲".into(),
        manual: true,
        reference: true,
        ..Default::default()
    };
    let rows = [
        (1, manual.clone()),
        (
            3,
            VoiceLabel {
                group: 2,
                ..manual.clone()
            },
        ),
    ]
    .into();
    let s = store.save_labels(0, &rows, true, true).unwrap();
    let mut edit = s.settings.clone();
    edit.overrides.insert(1, 2);
    assert!(store.update_speakers(edit).is_err());
    let mut edit = s.settings.clone();
    edit.bindings.insert(2, "乙".into());
    assert!(store.update_speakers(edit).is_err());
    assert_eq!(store.speakers().unwrap().unwrap(), s);
    let mut edit = s.settings;
    edit.bindings.insert(1, "乙".into());
    let saved = store.update_speakers(edit).unwrap();
    assert_eq!(saved.labels[&1], manual);
    assert_eq!(
        store.content("transcript").unwrap().matches("甲：").count(),
        2
    );
    assert_eq!(
        store.content("transcript").unwrap().matches("乙：").count(),
        1
    );
    let mut edit = store
        .save_labels(
            saved.settings.revision,
            &[(1, VoiceLabel::default())].into(),
            true,
            true,
        )
        .unwrap()
        .settings;
    edit.overrides.insert(1, 2);
    assert_eq!(
        store.update_speakers(edit).unwrap().effective_group(1),
        Some((false, 2))
    );
    store.close().unwrap();
}

#[test]
fn live_suggestion_exports_the_real_acoustic_group_even_for_old_zero_labels() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "实时分组").unwrap();
    store.enable_speakers(vec![]).unwrap();
    add(&store, 1, 3);
    let suggestion = VoiceLabel {
        group: 0,
        suggestion: "甲".into(),
        ..Default::default()
    };
    assert!(store.save_live_label(0, 1, &suggestion).unwrap());
    assert!(store.retry_export());
    let text = fs::read_to_string(store.directory().join("transcript.md")).unwrap();
    assert!(text.contains("发言人 3：") && !text.contains("未区分"));
    store.close().unwrap();
}

#[test]
fn assigning_an_unknown_to_a_review_group_follows_the_entry_across_reanalysis() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "手动指定").unwrap();
    store.enable_speakers(vec!["小周".into()]).unwrap();
    add(&store, 1, 0);
    add(&store, 2, 0);
    add(&store, 3, 1);
    let label = |group| VoiceLabel {
        group,
        ..Default::default()
    };
    let revision = store.speakers().unwrap().unwrap().settings.revision;
    let auto = store
        .save_labels(
            revision,
            &[(1, label(0)), (2, label(1)), (3, label(2))].into(),
            false,
            true,
        )
        .unwrap();
    let mut edit = auto.settings;
    edit.bindings.insert(1, "小周".into());
    for invalid in [1, 3, 99] {
        edit.review_links.insert(1, invalid);
        assert!(store.update_speakers(edit.clone()).is_err());
    }
    edit.review_links.insert(1, 2);
    edit.overrides.insert(1, 1);
    assert!(store.update_speakers(edit.clone()).is_err());
    edit.overrides.clear();
    let saved = store.update_speakers(edit).unwrap();
    assert_eq!(saved.effective_group(1), Some((true, 1)));
    assert_eq!(saved.effective_group(3), Some((false, 1)));
    let next = store
        .save_labels(
            saved.settings.revision,
            &[(1, label(4)), (2, label(5)), (3, label(2))].into(),
            false,
            true,
        )
        .unwrap();
    assert_eq!(next.effective_group(1), Some((true, 5)));
    store.close().unwrap();
    let reopened = MeetingStore::open(store.directory()).unwrap();
    let state = reopened.speakers().unwrap().unwrap();
    assert_eq!(state, next);
    let mut edit = state.settings;
    edit.review_links.clear();
    let reset = reopened.update_speakers(edit).unwrap();
    assert_eq!(reset.effective_group(1), Some((true, 4)));
}

#[test]
fn live_turns_are_atomic_replay_safe_and_keep_independent_entry_ids() {
    use lc_meetings::store::{LiveTurn, TurnSource};
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "快速接话").unwrap();
    store.enable_speakers(vec![]).unwrap();
    let part = |start, end, text, group, continued| LiveTurn {
        start,
        end,
        continued,
        trace: RecognizedText {
            text,
            original: None,
            speaker: Some(group),
        }
        .with_first_pass(None)
        .with_source(Some(TurnSource::System)),
    };
    let lines = || {
        vec![
            part(0., 3., "今天能完成吗？", 1, false),
            part(3., 5., "可以。", 2, false),
        ]
    };
    let first = store.append_live_turns("live:11", lines()).unwrap();
    assert_eq!(first.len(), 2);
    assert!(
        store
            .append_live_turns("live:11", lines())
            .unwrap()
            .is_empty()
    );
    let bad = vec![
        part(5., 6., "前句。", 2, true),
        part(6., 7., "无效。", 100, false),
    ];
    assert!(store.append_live_turns("live:12", bad).is_err());
    assert_eq!(store.entries(0, None).unwrap(), first);
    let third = store
        .append_live_turns("live:12", vec![part(5., 7., "下班前交。", 2, true)])
        .unwrap();
    assert_eq!(third[0].id, 3);
    let mut settings = store.speakers().unwrap().unwrap().settings;
    settings.overrides.insert(2, 33);
    let state = store.update_speakers(settings).unwrap();
    assert_eq!(state.continuations.get(&3), Some(&2));
    assert_eq!(state.effective_group(1), Some((false, 1)));
    assert_eq!(state.effective_group(2), Some((false, 33)));
    assert_eq!(state.effective_group(3), Some((false, 2)));
    store.close().unwrap();
    let reopened = MeetingStore::open(store.directory()).unwrap();
    assert_eq!(reopened.speakers().unwrap().unwrap(), state);
    assert_eq!(
        reopened
            .entries(0, None)
            .unwrap()
            .iter()
            .map(|e| e.text.as_str())
            .collect::<String>(),
        "今天能完成吗？可以。下班前交。"
    );
    reopened.close().unwrap();
}

#[test]
fn moving_a_representative_preserves_other_entries_and_pinned_names() {
    use lc_meetings::store::VoiceLabel;
    let root = TestDir::new();
    let store = MeetingStore::create(root.path(), "单句更正").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for i in 1..=5 {
        add(&store, i, 0);
    }
    let labels = [1, 1, 2, 2, 3]
        .into_iter()
        .enumerate()
        .map(|(i, group)| {
            (
                1 + i as i64,
                VoiceLabel {
                    group,
                    ..Default::default()
                },
            )
        })
        .collect();
    let initial = store.save_labels(0, &labels, false, true).unwrap();
    let mut edit = initial.settings;
    edit.review_links = [(3, 1), (4, 1)].into();
    let linked = store.update_speakers(edit).unwrap();
    let mut label = linked.labels[&3].clone();
    label.name = "甲".into();
    label.manual = true;
    label.reference = true;
    let named = store
        .save_corrections_with(
            linked.settings.revision,
            &[(3, label)].into(),
            |_, _| Ok(()),
        )
        .unwrap();
    let moved = store
        .move_speaker_with(named.settings.revision, 1, None, Some(5), |_, _| Ok(()))
        .unwrap();
    assert_eq!(moved.settings.review_links, [(1, 5), (3, 2), (4, 2)].into());
    assert_eq!(moved.identity(1).as_deref(), Some("review:3"));
    for id in 2..=5 {
        assert_eq!(moved.identity(id), named.identity(id));
        assert_eq!(moved.effective_group(id), named.effective_group(id));
    }
    assert_eq!(moved.labels, named.labels);
    store.close().unwrap();
    assert_eq!(
        MeetingStore::open(store.directory())
            .unwrap()
            .speakers()
            .unwrap()
            .unwrap(),
        moved
    );
}
