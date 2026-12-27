mod e1_support;
mod support;
use e1_support::*;
use lc_service::ServiceFacade;
use support::Scratch;

#[test]
fn move_between_existing_groups_then_correct_in_both_directions() {
    use lc_meetings::{MeetingStore, store::RecognizedText};
    let root = Scratch::new();
    let store = MeetingStore::create(&root.path().join("data/meetings"), "分组").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for (i, group) in [1, 1, 2].into_iter().enumerate() {
        store
            .append_recognition(
                &format!("live:{i}"),
                i as f64,
                i as f64 + 0.9,
                RecognizedText {
                    text: "测试",
                    speaker: Some(group),
                    original: None,
                },
                None,
            )
            .unwrap();
    }
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    let (desktop, _) = service(root.path(), Default::default());
    let meeting = desktop.open_meeting(store.directory()).unwrap();
    let id = &meeting.metadata.id;
    let mut edit = meeting.speakers.unwrap().settings;
    edit.overrides.insert(1, 2);
    let saved = desktop.update_speakers(id, edit).unwrap();
    let correct = |revision: u64, entry: i64, name: &str| {
        let p = serde_json::json!({"meeting_id":id,"revision":revision,
            "entry_id":entry,"scope":"group","name":name});
        desktop
            .voice_action("speakers.correct", p.as_object().unwrap())
            .unwrap()
    };
    let moved = correct(saved.settings.revision, 1, "甲");
    assert!(moved["labels"]["2"].is_null());
    assert_eq!(moved["labels"]["3"]["name"], "甲");
    let other = correct(saved.settings.revision + 1, 2, "乙");
    for (key, name) in [("1", "甲"), ("2", "乙"), ("3", "甲")] {
        assert_eq!(other["labels"][key]["name"], name);
    }
    desktop.close().unwrap();
    let store = MeetingStore::open(store.directory()).unwrap();
    assert_eq!(
        serde_json::to_value(store.speakers().unwrap()).unwrap(),
        other
    );
    let text = store.content("transcript").unwrap();
    assert_eq!(text.matches("甲：").count(), 2);
    assert_eq!(text.matches("乙：").count(), 1);
    store.close().unwrap();
}

#[test]
fn repeat_group_rename_and_undo_preserve_single_entry_and_teaching_source() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    let mut req = file_request(root.path());
    req.participants = Some(vec![]);
    desktop.start(req).unwrap();
    assert!(desktop.wait(LIMIT));
    let meeting = desktop.snapshot().unwrap().meeting.unwrap();
    let id = &meeting.metadata.id;
    let mut edit = meeting.speakers.unwrap().settings;
    edit.overrides = [(1, 33), (2, 33), (3, 33)].into();
    let rev = desktop.update_speakers(id, edit).unwrap().settings.revision;
    let change = |delta: u64, entry: i64, scope: &str, name: &str| {
        let p = serde_json::json!({"meeting_id":id,"revision":rev+delta,"entry_id":entry,"scope":scope,"name":name});
        desktop.voice_action("speakers.correct", p.as_object().unwrap())
    };
    change(0, 2, "entry", "乙").unwrap();
    let first = change(1, 1, "group", "林冉").unwrap();
    assert_eq!(first["undo_group_entry"], 1);
    let corrected = change(2, 1, "group", "林然").unwrap();
    for key in ["1", "3"] {
        assert_eq!(corrected["labels"][key]["name"], "林然");
    }
    assert_eq!(corrected["labels"]["2"]["name"], "乙");
    assert!(change(2, 1, "undo_group", "").is_err());
    assert!(change(3, 3, "undo_group", "").is_err());
    let restored = change(3, 1, "undo_group", "").unwrap();
    assert_eq!(restored["labels"], first["labels"]);
    assert!(restored["undo_group_entry"].is_null());
    assert!(change(4, 1, "undo_group", "").is_err());
    let retarget = change(4, 3, "group", "林然").unwrap();
    assert_eq!(retarget["labels"]["1"]["name"], "林然");
    assert_eq!(retarget["labels"]["3"]["reference"], true);
    assert_ne!(retarget["labels"]["1"]["reference"], true);
    change(5, 1, "entry", "丙").unwrap();
    assert!(change(6, 3, "undo_group", "").is_err());
    desktop.close().unwrap();
}

#[test]
fn group_correction_uses_saved_membership_and_excludes_unassigned_entries() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    let mut req = file_request(root.path());
    req.participants = Some(vec![]);
    desktop.start(req).unwrap();
    assert!(desktop.wait(LIMIT));
    let meeting = desktop.snapshot().unwrap().meeting.unwrap();
    let id = &meeting.metadata.id;
    let mut edit = meeting.speakers.unwrap().settings;
    edit.overrides = [(1, 33), (2, 0), (3, 33)].into();
    let saved = desktop.update_speakers(id, edit).unwrap();
    let correct = |entry: i64| {
        let p = serde_json::json!({"meeting_id":id,"revision":saved.settings.revision,
            "entry_id":entry,"scope":"group","name":"甲"});
        desktop.voice_action("speakers.correct", p.as_object().unwrap())
    };
    assert!(correct(2).is_err());
    let value = correct(1).unwrap();
    assert_eq!(value["labels"]["1"]["name"], "甲");
    assert_eq!(value["labels"]["3"]["name"], "甲");
    assert!(value["labels"]["2"].is_null());
    assert!(
        events
            .try_iter()
            .any(|e| e.name == "meeting.speakers" && e.payload["speakers"] == value)
    );
    assert_eq!(
        desktop
            .meeting_content("transcript")
            .unwrap()
            .text
            .matches("甲：")
            .count(),
        2
    );
    desktop.close().unwrap();
    let store = lc_meetings::MeetingStore::open(&meeting.directory).unwrap();
    assert_eq!(
        serde_json::to_value(store.speakers().unwrap()).unwrap(),
        value
    );
    store.close().unwrap();
}

#[test]
fn unsupported_audio_observer_stays_anonymous_and_manual_changes_are_scoped() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    desktop.configure_schedule(5, false).unwrap();
    let mut req = file_request(root.path());
    req.participants = Some(vec!["甲组".into(), "乙组".into()]);
    desktop.start(req).unwrap();
    assert!(desktop.wait(LIMIT));
    let snapshot = desktop.snapshot().unwrap();
    let meeting = snapshot.meeting.unwrap();
    let id = &meeting.metadata.id;
    let current = meeting.speakers.as_ref().unwrap();
    assert_eq!(current.turns.len(), 3);
    assert!(current.turns.values().all(|&v| v == 0));
    let mut edit = current.settings.clone();
    edit.overrides.insert(meeting.entries[0].id, 33);
    edit.overrides.insert(meeting.entries[2].id, 33);
    edit.bindings.insert(33, "甲组".into());
    assert!(desktop.update_speakers("another", edit.clone()).is_err());
    let result = desktop.update_speakers(id, edit.clone()).unwrap();
    assert!(desktop.update_speakers(id, edit).is_err());
    assert!(
        events
            .try_iter()
            .any(|e| e.name == "meeting.speakers" && e.payload["meeting_id"] == id.as_str())
    );
    let text = desktop.meeting_content("transcript").unwrap().text;
    assert_eq!(text.matches("甲组：").count(), 2);
    assert!(!text.contains("乙组"));
    let after = desktop.snapshot().unwrap();
    assert_eq!(after.translation_units, snapshot.translation_units);
    assert_eq!(after.captions, snapshot.captions);
    assert_eq!(after.meeting.unwrap().entries, meeting.entries);
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    assert!(
        desktop
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .speakers
            .is_none()
    );
    assert!(
        desktop
            .update_speakers(id, result.settings.clone())
            .is_err()
    );
    assert!(
        !desktop
            .meeting_content("all")
            .unwrap()
            .text
            .contains("甲组")
    );
    let reloaded = desktop.open_meeting(&meeting.directory).unwrap();
    assert_eq!(reloaded.speakers.unwrap(), result);
    assert_eq!(reloaded.entries, meeting.entries);
    desktop.close().unwrap();
}

#[test]
fn reject_rosters_on_captions_or_resume_and_validate_before_retiring_view() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.configure_schedule(5, false).unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    let old = desktop.snapshot().unwrap().meeting.unwrap();
    let mut req = request("captions");
    req.participants = Some(vec![]);
    assert!(desktop.start(req).is_err());
    let mut req = file_request(root.path());
    req.participants = Some(vec![]);
    req.resume = Some(lc_service::ResumeFile {
        meeting_id: old.metadata.id.clone(),
        committed_chunks: 0,
    });
    assert!(desktop.start(req).is_err());
    let mut req = request("meeting");
    req.participants = Some(vec!["不应回显".into(), "不应回显".into()]);
    assert!(!desktop.start(req).unwrap_err().message.contains("不应回显"));
    assert_eq!(desktop.snapshot().unwrap().meeting.unwrap(), old);
    desktop.close().unwrap();
}

#[test]
fn partial_reviews_never_merge_with_retained_groups_after_reopen() {
    use lc_meetings::{
        MeetingStore,
        store::{RecognizedText, VoiceLabel},
    };
    let root = Scratch::new();
    let store = MeetingStore::create(&root.path().join("data/meetings"), "跨轮").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for i in 1..=35 {
        store
            .append_recognition(
                &format!("k{i}"),
                i as f64,
                i as f64 + 0.8,
                RecognizedText {
                    text: "原文",
                    original: None,
                    speaker: Some(1),
                },
                None,
            )
            .unwrap();
    }
    let label = |group| VoiceLabel {
        group,
        ..Default::default()
    };
    let mut state = store
        .save_review_with(0, &[(1, label(1)), (2, label(2))].into(), |_, _| Ok(()))
        .unwrap();
    for i in (2..=35).chain(std::iter::repeat_n(35, 80)) {
        state = store
            .save_review_with(state.settings.revision, &[(i, label(1))].into(), |_, _| {
                Ok(())
            })
            .unwrap();
        assert_ne!(state.effective_group(1), state.effective_group(i));
    }
    let unique: std::collections::HashSet<_> = (1..=35).map(|i| state.effective_group(i)).collect();
    assert_eq!(unique.len(), 35);
    assert!(state.labels[&35].group >= 65);
    let mut settings = state.settings;
    settings.overrides.insert(3, 33);
    store.update_speakers(settings).unwrap();
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    let (desktop, _) = service(root.path(), Default::default());
    let meeting = desktop.open_meeting(store.directory()).unwrap();
    let speakers = meeting.speakers.unwrap();
    let p = serde_json::json!({"meeting_id":meeting.metadata.id,"revision":speakers.settings.revision,
        "entry_id":35,"scope":"group","name":"乙"});
    let updated = desktop
        .voice_action("speakers.correct", p.as_object().unwrap())
        .unwrap();
    assert_eq!(updated["labels"]["35"]["name"], "乙");
    desktop.close().unwrap();
    let db = MeetingStore::open(store.directory()).unwrap();
    let state = db.speakers().unwrap().unwrap();
    assert_eq!(state.effective_group(3), Some((false, 33)));
    assert_eq!(state.labels.values().filter(|l| l.name == "乙").count(), 1);
    assert_eq!(
        std::fs::read_to_string(db.directory().join("transcript.md"))
            .unwrap()
            .matches("乙：")
            .count(),
        1
    );
    db.close().unwrap();
}

#[test]
fn speaker_identity_moves_one_entry_and_rename_is_local_to_its_owner() {
    use lc_meetings::{
        MeetingStore,
        store::{RecognizedText, VoiceLabel},
    };
    let root = Scratch::new();
    let store = MeetingStore::create(&root.path().join("data/meetings"), "更正").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for (i, group) in [1, 1, 3, 3, 0, 0].into_iter().enumerate() {
        store
            .append_recognition(
                &format!("live:{i}"),
                i as f64,
                i as f64 + 0.9,
                RecognizedText {
                    text: "测试",
                    speaker: Some(group),
                    original: None,
                },
                None,
            )
            .unwrap();
    }
    store
        .save_live_label(
            0,
            1,
            &VoiceLabel {
                group: 1,
                name: "发言人3".into(),
                ..Default::default()
            },
        )
        .unwrap();
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    let (desktop, _) = service(root.path(), Default::default());
    let meeting = desktop.open_meeting(store.directory()).unwrap();
    let id = &meeting.metadata.id;
    let action = |rev, entry, scope: &str, group: Option<u32>, key: &str, name: &str| {
        let mut p = serde_json::json!({"meeting_id":id,"revision":rev,"entry_id":entry,"scope":scope,"name":name,"identity":key});
        if let Some(g) = group {
            p["target_group"] = g.into();
        }
        desktop.voice_action("speakers.correct", p.as_object().unwrap())
    };
    // A named entry is not a member of the acoustic group it came from.
    assert!(action(0, 1, "rename", None, "group:1", "小李").is_err());
    assert!(action(0, 5, "rename", None, "", "小李").is_err());
    let named = action(0, 1, "rename", None, "name:发言人3", "小张").unwrap();
    assert_eq!(named["labels"]["1"]["name"], "发言人3");
    assert_eq!(named["labels"]["1"]["manual"], false);
    assert_eq!(named["settings"]["display_names"]["name:发言人3"], "小张");
    assert!(action(0, 1, "move", Some(3), "", "").is_err());
    let moved = action(1, 1, "move", Some(3), "", "").unwrap();
    assert_eq!(moved["settings"]["overrides"], serde_json::json!({"1":3}));
    assert_eq!(moved["turns"]["1"], 1);
    let renamed = action(2, 1, "rename", None, "group:3", "小李").unwrap();
    assert_eq!(
        renamed["settings"]["overrides"],
        moved["settings"]["overrides"]
    );
    assert_eq!(renamed["labels"], moved["labels"]);
    assert_eq!(renamed["settings"]["participants"], serde_json::json!([]));
    assert!(action(3, 2, "rename", None, "group:1", "小李").is_err());
    let pinned = action(3, 5, "entry", None, "", "其他人").unwrap();
    assert_eq!(pinned["labels"]["5"]["reference"], true);
    assert!(action(4, 5, "move", Some(29), "", "").is_err());
    let updated = action(4, 5, "move", Some(3), "", "").unwrap();
    assert!(updated["labels"]["5"].is_null());
    assert_eq!(
        updated["settings"]["overrides"],
        serde_json::json!({"1":3,"5":3})
    );
    desktop.close().unwrap();
    let text = std::fs::read_to_string(store.directory().join("transcript.md")).unwrap();
    assert_eq!(text.matches("小李：").count(), 4);
    assert_eq!(text.matches("发言人 1：").count(), 1);
    assert_eq!(text.matches("未区分：").count(), 1);
    let opened = MeetingStore::open(store.directory()).unwrap();
    let state = opened.speakers().unwrap().unwrap();
    assert_eq!(state.identity(1).as_deref(), Some("group:3"));
    assert_eq!(state.settings.display_names["group:3"], "小李");
    assert_eq!(state.identity(6), None);
    assert_eq!(state.identity(2).as_deref(), Some("group:1"));
    assert_eq!(state.identity(5).as_deref(), Some("group:3"));
}

#[test]
fn a_review_name_cannot_migrate_to_a_newly_recycled_number() {
    use lc_meetings::{
        MeetingStore,
        store::{RecognizedText, VoiceLabel},
    };
    let scratch = Scratch::new();
    let store = MeetingStore::create(&scratch.path().join("data/meetings"), "复测").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for i in 1..=3 {
        store
            .append_recognition(
                &format!("k{i}"),
                i as f64,
                i as f64 + 0.5,
                RecognizedText {
                    text: "原文",
                    speaker: Some(1),
                    original: None,
                },
                None,
            )
            .unwrap();
    }
    let review = |rev, groups: [u32; 3]| {
        let labels = groups
            .into_iter()
            .enumerate()
            .map(|(i, group)| {
                (
                    (i + 1) as i64,
                    VoiceLabel {
                        group,
                        ..Default::default()
                    },
                )
            })
            .collect();
        store.save_review_with(rev, &labels, |_, _| Ok(())).unwrap()
    };
    review(0, [1, 1, 2]);
    store.rename_speaker(1, 1, "review:1", "小李").unwrap();
    let same = review(2, [2, 2, 1]);
    assert_eq!(
        same.settings.display_names[&same.identity(1).unwrap()],
        "小李"
    );
    assert!(
        !same
            .settings
            .display_names
            .contains_key(&same.identity(3).unwrap())
    );
    let split = review(3, [2, 1, 1]);
    assert!(split.settings.display_names.is_empty());
    assert!(
        store
            .speakers()
            .unwrap()
            .unwrap()
            .settings
            .display_names
            .is_empty()
    );
}

#[test]
fn merge_review_groups_preserves_exceptions_and_undo_restores_previous_moves() {
    use lc_meetings::{
        MeetingStore,
        store::{RecognizedText, VoiceLabel},
    };
    let scratch = Scratch::new();
    let store = MeetingStore::create(&scratch.path().join("data/meetings"), "复测").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for i in 1..=7 {
        store
            .append_recognition(
                &format!("k{i}"),
                i as f64,
                i as f64 + 0.5,
                RecognizedText {
                    text: "原文",
                    speaker: Some(1),
                    original: None,
                },
                None,
            )
            .unwrap();
    }
    let review = |rev, groups: [u32; 7]| {
        let labels = groups
            .into_iter()
            .enumerate()
            .map(|(i, group)| {
                (
                    (i + 1) as i64,
                    VoiceLabel {
                        group,
                        ..Default::default()
                    },
                )
            })
            .collect();
        store.save_review_with(rev, &labels, |_, _| Ok(())).unwrap()
    };

    review(0, [1, 1, 1, 2, 2, 3, 3]);
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    let (desktop, _) = service(scratch.path(), Default::default());
    let meeting = desktop.open_meeting(store.directory()).unwrap();
    let id = &meeting.metadata.id;
    let call = |revision, entry, scope: &str, anchor, name: &str| {
        let p = serde_json::json!({"meeting_id":id,"revision":revision,"entry_id":entry,
            "scope":scope,"anchor":anchor,"name":name});
        desktop.voice_action("speakers.correct", p.as_object().unwrap())
    };
    call(1, 6, "move", 1, "").unwrap();
    call(2, 2, "entry", 0, "保留").unwrap();
    let initial = call(3, 1, "group", 0, "原名").unwrap();
    assert!(call(4, 2, "merge", 4, "").is_err());
    assert!(call(4, 1, "merge", 3, "").is_err());
    assert!(call(4, 4, "merge", 1, "").is_err());
    assert!(call(4, 1, "merge", 99, "").is_err());
    let m = call(4, 1, "merge", 4, "").unwrap();
    assert_eq!(
        m["settings"]["review_links"],
        serde_json::json!({"1":4,"3":4,"6":4})
    );
    assert_eq!(m["labels"]["2"]["name"], "保留");
    assert_eq!(m["labels"]["1"]["name"], "");
    assert_eq!(m["undo_group_entry"], 1);
    assert!(call(4, 1, "undo_group", 0, "").is_err());
    let undo = call(5, 1, "undo_group", 0, "").unwrap();
    assert_eq!(undo["labels"], initial["labels"]);
    assert_eq!(
        undo["settings"]["review_links"],
        initial["settings"]["review_links"]
    );
    call(6, 4, "group", 0, "目标").unwrap();
    let named = call(7, 1, "merge", 4, "").unwrap();
    for key in ["1", "3", "6"] {
        assert_eq!(named["labels"][key]["name"], "目标");
        assert_ne!(named["labels"][key]["reference"], true);
    }
    desktop.close().unwrap();
    let reopened = MeetingStore::open(store.directory()).unwrap();
    let state = reopened.speakers().unwrap().unwrap();
    assert_eq!(state.identity(1).as_deref(), Some("name:目标"));
    assert_eq!(state.effective_group(1), Some((true, 2)));
    assert_eq!(state.effective_group(2), Some((true, 1)));
    assert_eq!(state.identity(2).as_deref(), Some("name:保留"));
    let undo = reopened
        .undo_speaker_group_with(8, 1, |_, _, _| Ok(()))
        .unwrap();
    assert_eq!(undo.effective_group(6), Some((true, 1)));
    assert_eq!(undo.identity(1).as_deref(), Some("name:原名"));
    assert_eq!(undo.identity(5).as_deref(), Some("name:目标"));
    assert_eq!(undo.settings.review_links, [(6, 1)].into());
}
