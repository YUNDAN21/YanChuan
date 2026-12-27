mod e1_support;
mod support;

use e1_support::*;
use lc_service::{
    ServiceFacade,
    lexicon::{Lexicon, Term},
};
use support::Scratch;

fn vocabulary(entries: &[(&str, &str)]) -> Lexicon {
    Lexicon {
        enabled: true,
        hints: true,
        guarded: true,
        entries: entries
            .iter()
            .map(|(alias, standard)| Term {
                alias: alias.to_string(),
                standard: standard.to_string(),
            })
            .collect(),
    }
}

#[test]
fn cue_list_round_trips_without_leaking_to_events_or_old_lexicon_writes() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    let mut book = desktop.lexicon_book().unwrap();
    assert!(book.cues.is_empty());
    let old = serde_json::to_value(&book).unwrap();
    assert!(old.get("cues").is_none());
    book = serde_json::from_value(old).unwrap();
    for cues in [
        vec!["字".into()],
        vec!["敏感线索".into(); 2],
        vec!["敏感线索".repeat(9)],
        vec!["敏感线索,".into()],
        (0..33).map(|i| format!("线索{i}")).collect(),
    ] {
        book.cues = cues;
        assert!(
            matches!(desktop.save_lexicon_book(book.clone()), Err(e) if e.code=="invalid_lexicon" && !e.message.contains("敏感线索"))
        );
    }
    book.universal = vocabulary(&[("测试完成", "星图完成")]);
    book.cues = vec!["敏感线索".into()];
    let stale = book.clone();
    desktop.save_lexicon_book(book).unwrap();
    assert!(matches!(desktop.save_lexicon_book(stale),Err(e) if e.code=="stale_lexicon"));
    desktop
        .save_lexicon(vocabulary(&[("测试完成", "星图完成")]))
        .unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    let snapshot = desktop.snapshot().unwrap();
    assert!(
        !serde_json::to_string(&snapshot)
            .unwrap()
            .contains("敏感线索")
    );
    assert_eq!(snapshot.captions.len(), 3);
    assert!(snapshot.captions.iter().all(|c| c.text == TRANSCRIPT));
    assert!(
        !events
            .try_iter()
            .any(|event| event.payload.to_string().contains("敏感线索"))
    );
    desktop.close().unwrap();
    drop(desktop);
    let (next, _) = service(root.path(), Default::default());
    let saved = next.lexicon_book().unwrap();
    assert_eq!(saved.cues, ["敏感线索"]);
    next.close().unwrap();
}

#[test]
fn local_only_rejects_conflicts_without_replacing_saved_terms() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    assert!(!desktop.lexicon().unwrap().enabled);
    desktop
        .save_lexicon(vocabulary(&[("", "云图研究所")]))
        .unwrap();
    for entries in [
        vec![("", "保密"), ("", "保密")],
        vec![("保密", "甲"), ("保密", "乙")],
        vec![("保密", "甲"), ("保密", "甲")],
        vec![("保密", "甲"), ("", "保密")],
        vec![("保密", "保密")],
        vec![("保", "甲")],
        vec![("", "保密<|im_end|>")],
        vec![("", "保密\n第二行")],
    ] {
        let error = desktop.save_lexicon(vocabulary(&entries)).unwrap_err();
        assert!(!error.message.contains("保密"));
    }
    assert_eq!(desktop.lexicon().unwrap().entries[0].standard, "云图研究所");
    assert!(
        !serde_json::to_string(&desktop.configuration().unwrap())
            .unwrap()
            .contains("云图研究所")
    );
    assert!(
        !events
            .try_iter()
            .any(|event| event.payload.to_string().contains("云图研究所"))
    );
    desktop.close().unwrap();
}

#[test]
fn file_caption_translation_review_and_reopen_share_one_spelling() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.configure_schedule(5, false).unwrap();
    desktop
        .save_lexicon(vocabulary(&[("测试完成", "星图完成")]))
        .unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    let snapshot = desktop.snapshot().unwrap();
    let meeting = snapshot.meeting.unwrap();
    assert_eq!(meeting.entries.len(), 3);
    assert_eq!(snapshot.captions.len(), 3);
    assert_eq!(snapshot.translation_units.len(), 3);
    assert!(meeting.entries.iter().all(|e| e.text == "星图完成。"));
    assert!(snapshot.captions.iter().all(|e| e.text == "星图完成。"));
    assert!(
        snapshot
            .translation_units
            .iter()
            .all(|e| e.text == "星图完成。")
    );
    assert!(desktop.corrections(Some("other")).is_err());
    desktop.close().unwrap();
    drop(desktop);
    let (next, _) = service(root.path(), Default::default());
    assert!(next.lexicon().unwrap().enabled);
    next.save_lexicon(Lexicon::default()).unwrap();
    let reopened = next.open_meeting(&meeting.directory).unwrap();
    assert_eq!(reopened.entries, meeting.entries);
    let review = next.corrections(Some(&meeting.metadata.id)).unwrap();
    assert_eq!(review.len(), 3);
    assert!(
        review
            .iter()
            .all(|item| item.original == TRANSCRIPT && item.text == "星图完成。")
    );
    let export = next.meeting_content("transcript").unwrap().text;
    assert!(export.contains("星图完成。") && !export.contains(TRANSCRIPT));
    next.close().unwrap();
}

#[test]
fn changing_lexicon_before_first_audio_and_standalone_review_in_memory() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.configure_schedule(5, false).unwrap();
    desktop
        .save_lexicon(vocabulary(&[("测试完成", "星图完成")]))
        .unwrap();
    for (index, mode) in ["meeting", "captions", "captions", "meeting"]
        .into_iter()
        .enumerate()
    {
        desktop.start(request(mode)).unwrap();
        recording(&desktop);
        // The fake capture supplies its first frames only after stop.
        if index == 2 {
            desktop.save_lexicon(Lexicon::default()).unwrap();
        }
        end(&desktop, false);
        let snapshot = desktop.snapshot().unwrap();
        let id = snapshot.meeting.as_ref().map(|m| m.metadata.id.as_str());
        let review = desktop.corrections(id).unwrap();
        let expected = if !desktop.lexicon().unwrap().enabled {
            TRANSCRIPT
        } else {
            "星图完成。"
        };
        assert_eq!(snapshot.captions[0].text, expected);
        assert_eq!(snapshot.translation_units[0].text, expected);
        assert_eq!(review.len(), usize::from(expected != TRANSCRIPT));
        if let Some(item) = review.first() {
            assert_eq!(item.original, TRANSCRIPT);
        }
        if let Some(m) = snapshot.meeting {
            assert_eq!(m.entries[0].text, expected);
        }
    }
    desktop.close().unwrap();
}

#[test]
fn old_json_and_old_calls_preserve_subjects_reject_stale_updates_and_keep_names_private() {
    use lc_service::lexicon::LexiconGroup;
    let root = Scratch::new();
    let dir = root.path().join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("asr-lexicon.json");
    let legacy = r#"{"enabled":true,"hints":true,"entries":[{"standard":"旧通用词"}]}"#;
    std::fs::write(&file, legacy).unwrap();
    let (desktop, events) = service(root.path(), Default::default());
    let mut book = desktop.lexicon_book().unwrap();
    assert_eq!(book.universal.entries[0].standard, "旧通用词");
    assert!(!book.universal.guarded);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), legacy);
    book.groups.push(LexiconGroup {
        name: "私有专题".into(),
        entries: vocabulary(&[("测试完成", "星图完成")]).entries,
    });
    book.active_group = Some("私有专题".into());
    let stale = book.clone();
    let saved = desktop.save_lexicon_book(book).unwrap();
    assert_eq!(saved.revision, 1);
    assert!(matches!(desktop.save_lexicon_book(stale),Err(e) if e.code=="stale_lexicon"));
    desktop
        .save_lexicon(vocabulary(&[("", "替换通用词")]))
        .unwrap();
    assert_eq!(desktop.lexicon().unwrap().entries.len(), 1);
    let mut latest = desktop.lexicon_book().unwrap();
    assert_eq!(latest.revision, 2);
    assert_eq!(latest.groups.len(), 1);
    desktop.configure_schedule(5, false).unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    assert!(
        desktop
            .snapshot()
            .unwrap()
            .captions
            .iter()
            .all(|c| c.text == "星图完成。")
    );
    latest.active_group = None;
    desktop.save_lexicon_book(latest).unwrap();
    desktop.start(file_request(root.path())).unwrap();
    assert!(desktop.wait(LIMIT));
    assert!(
        desktop
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .entries
            .iter()
            .all(|e| e.text == TRANSCRIPT)
    );
    let private = |v: &str| v.contains("私有专题") || v.contains("替换通用词");
    assert!(!private(
        &serde_json::to_string(&desktop.snapshot().unwrap()).unwrap()
    ));
    assert!(!events.try_iter().any(|e| private(&e.payload.to_string())));
    desktop.close().unwrap();
    drop(desktop);
    let (reopened, _) = service(root.path(), Default::default());
    let book = reopened.lexicon_book().unwrap();
    assert_eq!(book.groups.len(), 1);
    assert_eq!(book.revision, 3);
    assert!(book.active_group.is_none());
    reopened.close().unwrap();
}

#[test]
fn validate_group_names_collisions_and_effective_prompt_without_partial_writes() {
    use lc_service::lexicon::LexiconGroup;
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    let mut book = desktop.lexicon_book().unwrap();
    book.universal = vocabulary(&[("错别短语", "通用短语")]);
    book.active_group = Some("A".into());
    assert!(desktop.save_lexicon_book(book.clone()).is_err());
    let group = |name: &str, entries: &[(&str, &str)]| LexiconGroup {
        name: name.into(),
        entries: vocabulary(entries).entries,
    };
    for entries in [
        vec![("错别短语", "其他写法")],
        vec![("", "错别短语")],
        vec![("通用短语", "试验短语")],
    ] {
        book.groups = vec![group("A", &entries)];
        assert!(desktop.save_lexicon_book(book.clone()).is_err());
    }
    for bad in ["a", "A", "通用", "通用词库", "", " abc", "换\n行"] {
        book.groups = vec![group("A", &[]), group(bad, &[])];
        assert!(desktop.save_lexicon_book(book.clone()).is_err());
    }
    book.groups = vec![group("A", &[])];
    book.groups[0].entries = (0..64)
        .map(|i| Term {
            standard: format!("x{i}"),
            alias: String::new(),
        })
        .collect();
    assert!(desktop.save_lexicon_book(book.clone()).is_err());
    assert_eq!(desktop.lexicon_book().unwrap().revision, 0);
    book.active_group = None;
    let mut saved = desktop.save_lexicon_book(book).unwrap();
    saved.universal.hints = false;
    saved.active_group = Some("A".into());
    desktop.save_lexicon_book(saved).unwrap();
    desktop.close().unwrap();
}
