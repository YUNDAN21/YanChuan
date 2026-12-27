mod e1_support;
mod support;

use e1_support::*;
use lc_meetings::store::{EditAction, TextEdit};
use lc_service::{
    ServiceFacade,
    lexicon::{Lexicon, Term},
};
use support::Scratch;

fn replacement(id: i64, revision: u32, from: &str, to: &str) -> TextEdit {
    TextEdit {
        entry_id: id,
        revision,
        action: EditAction::Replace {
            start_utf16: 0,
            end_utf16: from.encode_utf16().count() as u32,
            expected: from.into(),
            replacement: to.into(),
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
fn middle_entry_reprojects_in_place_rejects_stale_and_never_reuses_a_translation_id() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    desktop.configure_schedule(5, false).unwrap();
    desktop
        .save_lexicon(Lexicon {
            enabled: true,
            hints: false,
            guarded: false,
            entries: vec![Term {
                standard: "星图完成".into(),
                alias: "测试完成".into(),
            }],
        })
        .unwrap();
    let mut req = file_request(root.path());
    req.participants = Some(vec!["甲方".into()]);
    desktop.start(req).unwrap();
    assert!(desktop.wait(LIMIT));
    let before = desktop.snapshot().unwrap();
    let data = before.meeting.unwrap();
    assert_eq!(data.edits.as_ref().unwrap().len(), 0);
    let id = &data.metadata.id;
    let key = data.entries[1].id;
    let phrase = "新".repeat(40);
    let edit = replacement(key, 0, "星图", &phrase);
    assert!(desktop.review_text("another", key).is_err());
    assert!(desktop.edit_text("another", edit.clone()).is_err());
    assert!(
        desktop
            .edit_text(id, replacement(999, 0, "星图", "试验"))
            .is_err()
    );
    let changed = desktop.edit_text(id, edit.clone()).unwrap();
    assert!(desktop.edit_text(id, edit).is_err());
    let review = desktop.review_text(id, key).unwrap();
    assert_eq!(review.original, TRANSCRIPT);
    assert_eq!(review.automatic, "星图完成。");
    assert_eq!(review.current, changed.entry.text);
    let after = desktop.snapshot().unwrap();
    let updated = after.meeting.unwrap();
    assert_eq!(updated.metadata, data.metadata);
    assert_eq!(updated.speakers, data.speakers);
    assert_eq!(updated.edits.unwrap()[&key], changed.state);
    assert_eq!(updated.entries[1], changed.entry);
    assert_eq!(after.captions[0], before.captions[0]);
    assert_eq!(after.captions[1].text, changed.entry.text);
    assert_eq!(after.captions[2], before.captions[2]);
    let units = &after.translation_units;
    assert!(units.len() > 3);
    assert_eq!(units.first(), before.translation_units.first());
    assert_eq!(units.last(), before.translation_units.last());
    assert!(
        !units
            .iter()
            .any(|u| u.key == before.translation_units[1].key)
    );
    assert_eq!(
        units[1..units.len() - 1]
            .iter()
            .map(|u| u.text.as_str())
            .collect::<String>(),
        changed.entry.text
    );
    assert!(events.try_iter().any(|e| e.name == "meeting.edited"
        && e.payload["meeting_id"] == id.as_str()
        && e.payload["translation"]["removed"][0] == before.translation_units[1].key));
    assert_eq!(
        desktop.corrections(Some(id)).unwrap()[1].text,
        review.automatic
    );
    assert!(
        desktop
            .meeting_content("all")
            .unwrap()
            .text
            .contains(&phrase)
    );
    desktop.edit_text(id, undo(key, 1)).unwrap();
    let undone = desktop.snapshot().unwrap();
    assert_eq!(undone.captions, before.captions);
    assert_eq!(undone.translation_units.len(), 3);
    assert_eq!(
        undone.translation_units[1].text,
        before.translation_units[1].text
    );
    assert_ne!(
        undone.translation_units[1].key,
        before.translation_units[1].key
    );
    assert!(!desktop.review_text(id, key).unwrap().state.can_undo);
    desktop.close().unwrap();
}

#[test]
fn live_correction_persists_and_reopening_never_changes_unrelated_captions_or_legacy_data() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.configure_schedule(5, false).unwrap();
    desktop.start(request("meeting")).unwrap();
    recording(&desktop);
    end(&desktop, false);
    let data = desktop.snapshot().unwrap().meeting.unwrap();
    let id = &data.metadata.id;
    let change = replacement(data.entries[0].id, 0, "测试", "课题");
    desktop.edit_text(id, change.clone()).unwrap();
    let result = desktop.snapshot().unwrap();
    assert_eq!(result.captions[0].text, "课题完成。");
    assert_eq!(result.translation_units[0].text, "课题完成。");
    let old = desktop
        .open_meeting(&historical_meeting(root.path(), "历史会议"))
        .unwrap();
    assert!(old.edits.is_none());
    assert!(desktop.edit_text(id, undo(data.entries[0].id, 1)).is_err());
    assert!(
        desktop
            .edit_text(&old.metadata.id, replacement(1, 0, "原文", "失败"))
            .is_err()
    );
    assert_eq!(
        desktop.snapshot().unwrap().meeting.unwrap().entries,
        old.entries
    );
    let again = desktop.open_meeting(&data.directory).unwrap();
    assert!(again.edits.unwrap()[&data.entries[0].id].can_undo);
    desktop.edit_text(id, undo(data.entries[0].id, 1)).unwrap();
    let reopened = desktop.snapshot().unwrap();
    assert_eq!(reopened.meeting.unwrap().entries, data.entries);
    assert!(reopened.captions.is_empty());
    assert!(reopened.translation_units.is_empty());
    desktop.close().unwrap();
}
