use super::*;
use crate::e1_support::service;
use crate::models::test_support::Scratch;

#[cfg(windows)]
#[test]
fn library_history_is_scoped_read_only_and_separates_tracks() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    let sh = &desktop.shared;
    let store = MeetingStore::create(&sh.meetings, "历史录音").unwrap();
    let id = store.metadata().unwrap().id;
    store.enable_speakers(vec![]).unwrap();
    for (i, key) in ["live:mic:a", "live:system:b"].iter().enumerate() {
        let start = i as f64 * 4.;
        store
            .append_recognition(
                key,
                start,
                start + 4.,
                RecognizedText {
                    text: "会议发言",
                    original: None,
                    speaker: Some(1),
                },
                None,
            )
            .unwrap();
    }
    let label = VoiceLabel {
        manual: true,
        reference: true,
        name: "甲".into(),
        group: 1,
        ..Default::default()
    };
    store
        .save_corrections_with(0, &[(1, label)].into(), |_, _| Ok(()))
        .unwrap();
    let rec = MeetingRecording::new(store.directory(), Arc::new(|_| panic!()), None);
    rec.append_stereo(&[7, 0, 9, 0].repeat(8 * 16000));
    rec.finish();
    store.set_status("ended", true).unwrap();
    let before = store.speakers().unwrap();
    store.close().unwrap();
    Vault {
        enabled: true,
        ..Default::default()
    }
    .save(&sh.data, true)
    .unwrap();
    let call = |method, p: Value| desktop.voice_action(method, p.as_object().unwrap());
    assert_eq!(
        call("voiceprints.recordings", json!({})).unwrap()[0]["id"],
        id
    );
    assert!(call("voiceprints.excerpts", json!({"meeting_id":"unknown"})).is_err());
    let data = call("voiceprints.excerpts", json!({"meeting_id":id,"auto":true})).unwrap();
    assert!(data["unavailable"].is_string());
    assert!(
        call(
            "voiceprints.recommendations",
            json!({"token":"stale","cancel":true})
        )
        .is_err()
    );
    assert!(
        call(
            "voiceprints.recommendations",
            json!({"token":data["token"]})
        )
        .is_err()
    );
    assert_eq!(data["clips"][0]["assigned"], "甲");
    let token = &data["token"];
    for (index, expected) in [(0, 7), (1, 9)] {
        let audio = call("voiceprints.preview", json!({"token":token,"id":index})).unwrap();
        assert_eq!(audio.as_array().unwrap().len(), 64000);
        assert_eq!(audio[0], expected);
    }
    assert!(call("voiceprints.preview", json!({"token":"old","id":0})).is_err());
    assert!(
        sh.voice_history
            .lock()
            .as_mut()
            .unwrap()
            .read(&[0, 1], Some("乙"))
            .is_err()
    );
    call("voiceprints.release", json!({"token":"stale"})).unwrap();
    assert!(sh.voice_history.lock().is_some());
    let reopened = MeetingStore::open(store.directory()).unwrap();
    let label = VoiceLabel {
        manual: true,
        reference: true,
        name: "乙".into(),
        group: 1,
        ..Default::default()
    };
    let revision = before.as_ref().unwrap().settings.revision;
    reopened
        .save_corrections_with(revision, &[(1, label)].into(), |_, _| Ok(()))
        .unwrap();
    let before = reopened.speakers().unwrap();
    reopened.close().unwrap();
    assert!(
        sh.voice_history
            .lock()
            .as_mut()
            .unwrap()
            .read(&[0, 1], Some("甲"))
            .is_err()
    );
    call("voiceprints.release", json!({"token":token})).unwrap();
    assert!(call("voiceprints.preview", json!({"token":token,"id":0})).is_err());
    assert!(sh.current_store().is_none());
    assert_eq!(
        MeetingStore::recorded_turns(store.directory()).unwrap().2,
        before
    );
    assert!(Vault::load(&sh.data).unwrap().bank.people.is_empty());
}

#[test]
fn library_rejects_bad_inline_samples_and_stale_revisions() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    let sh = &desktop.shared;
    Vault {
        enabled: true,
        ..Default::default()
    }
    .save(&sh.data, true)
    .unwrap();
    let params = json!({"revision":0,"name":"甲","clips":[]});
    assert!(
        desktop
            .voice_action("voiceprints.add", params.as_object().unwrap())
            .is_err()
    );
    assert_eq!(Vault::revision(&sh.data).unwrap(), 1);
    assert!(Vault::load(&sh.data).unwrap().bank.people.is_empty());
}

#[test]
fn inline_pcm_is_bounded() {
    assert!(inline_clips(&json!([])).is_err());
    let mut inputs = json!([{"start":0,"pcm":vec![1;32000]},{"start":32000,"pcm":vec![2;32000]}]);
    assert_eq!(inline_clips(&inputs).unwrap()[1].pcm[0], 2);
    inputs[0]["pcm"][0] = json!(40000);
    assert!(inline_clips(&inputs).is_err());
    inputs[0]["pcm"] = json!(vec![0; 80001]);
    assert!(inline_clips(&inputs).is_err());
}
