use super::*;

#[test]
fn companion_failure_rolls_back_labels_and_allows_exact_retry() {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let store = MeetingStore::create(&dir, "双库").unwrap();
    store.enable_speakers(vec![]).unwrap();
    let mut settings = store.speakers().unwrap().unwrap().settings;
    settings.participants.push("甲".into());
    let vault = Vault::default();
    let fail = store.update_speakers_with(settings.clone(), |db, _| {
        vault.coupled_save(db, &dir, true)?;
        Err(lc_meetings::MeetingError::request_failed("injected"))
    });
    assert!(fail.is_err());
    assert_eq!(Vault::revision(&dir).unwrap(), 0);
    assert_eq!(store.speakers().unwrap().unwrap().settings.revision, 0);
    let updated = store
        .update_speakers_with(settings, |db, _| vault.coupled_save(db, &dir, true))
        .unwrap();
    assert_eq!(Vault::revision(&dir).unwrap(), 1);
    assert!(
        store
            .update_speakers_with(updated.settings.clone(), |db, _| vault
                .coupled_save(db, &dir, true))
            .is_err()
    );
    store.close().unwrap();
    let reopened = MeetingStore::open(store.directory()).unwrap();
    assert_eq!(reopened.speakers().unwrap().unwrap(), updated);
    reopened.close().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn processed_only_does_not_consume_undo_or_duplicate_renamed_source() {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let mut v = Vault::default();
    v.sources.insert("file:123".into(), "a".into());
    assert!(!v.claim_source("file".into(), "b"));
    assert!(v.claim_source("other".into(), "b"));
    v.save(&dir, false).unwrap();
    let mut v = Vault::load(&dir).unwrap();
    v.enabled = true;
    v.save(&dir, false).unwrap();
    let mut v = Vault::load(&dir).unwrap();
    assert!(v.bank.finish("c", "2026", &[]));
    v.progress(&dir).unwrap();
    Vault::load(&dir).unwrap().undo(&dir).unwrap();
    let v = Vault::load(&dir).unwrap();
    assert!(!v.enabled);
    assert!(v.bank.processed.contains("c"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn full_candidate_pool_does_not_claim_a_rejected_sample() {
    let mut bank = Bank::default();
    let sample = |id: usize, quality, seconds| {
        let mut vector = vec![0.; 192];
        vector[10] = 0.8;
        vector[id] = 0.6;
        Sample {
            id: id as i64,
            start: 0.,
            end: 5.,
            vector,
            quality,
            seconds,
            overlap: false,
        }
    };
    bank.people.insert(
        "k".into(),
        lc_voice::Person {
            name: "甲".into(),
            samples: vec![core(10)],
        },
    );
    for i in 0..4 {
        bank.processed.insert(i.to_string());
        assert!(bank.nominate("k", &i.to_string(), &sample(i, 1., 4.)));
    }
    bank.processed.insert("new".into());
    assert!(!bank.nominate("k", "new", &sample(4, 0.55, 1.5)));
    assert!(bank.people["k"].samples.iter().all(|e| e.meeting != "new"));
}

#[test]
fn truncated_recording_is_rejected_before_analysis() {
    use lc_meetings::recordings::MeetingRecording;
    struct Running;
    impl Cancellation for Running {
        fn is_set(&self) -> bool {
            false
        }
    }
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let store = MeetingStore::create(&dir, "合成测试").unwrap();
    let wav = MeetingRecording::new(store.directory(), Arc::new(|e| panic!("{e}")), None);
    wav.append_pcm(&vec![0; 60 * 16000 * 2]);
    wav.finish();
    store.enable_speakers(vec![]).unwrap();
    let add = |key: &str, start, end, text: &str| {
        store
            .append_recognition(
                key,
                start,
                end,
                lc_meetings::store::RecognizedText {
                    text,
                    original: None,
                    speaker: Some(1),
                },
                None,
            )
            .unwrap();
    };
    add("1", 58., 60.001, "前半段");
    let read = || audio(&store, &Running, &store.entries(0, None).unwrap());
    assert_eq!(read().unwrap().unwrap().0.len(), 60 * 16000);
    add("2", 59., 61., "跨越末尾");
    assert!(read().unwrap_err().message.contains("录音不完整"));
    add("3", 90., 91., "后半段");
    let labels = Labels::from([(
        3,
        VoiceLabel {
            group: 1,
            name: "甲".into(),
            manual: true,
            ..Default::default()
        },
    )]);
    let prior = store.save_labels(0, &labels, true, true).unwrap();
    let path = store.directory().join("transcript.md");
    let before = fs::read(&path).unwrap();
    assert!(read().is_err());
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(store.speakers().unwrap().unwrap(), prior);
    assert_eq!(Vault::revision(&dir).unwrap(), 0);
    store.close().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn long_overlaps_include_nested_and_short_intervals() {
    let mut ranges = vec![(0., 90.)];
    for i in 0..11 {
        let a = 1. + 4. * i as f64;
        ranges.push((a, a + if i == 5 { 0.1 } else { 3. }));
    }
    ranges.extend([(90., 91.), (90.95, 92.), (93., 99.), (93., 98.)]);
    let flags = overlaps(&ranges);
    assert!(flags[..12].iter().all(|f| *f));
    assert_eq!(&flags[12..], &[false, false, true, true]);
}

#[test]
fn corrections_retract_all_shared_claims_and_only_name_current_review() {
    let mut state = Speakers::default();
    let mut job = Voices {
        meeting: "m".into(),
        ..Default::default()
    };
    let mut vault = Vault {
        enabled: true,
        ..Default::default()
    };
    vault.bank.processed.insert("m".into());
    vault.claims.insert("m".into(), Default::default());
    for name in ["甲", "乙"] {
        vault.bank.people.insert(
            name.into(),
            lc_voice::Person {
                name: name.into(),
                samples: vec![core(if name == "甲" { 0 } else { 1 })],
            },
        );
    }
    let mut vector = vec![0.; 192];
    vector[0] = 0.8;
    vector[2] = 0.6;
    let x = Sample {
        id: 7,
        start: 0.,
        end: 8.,
        seconds: 7.,
        quality: 0.9,
        overlap: false,
        vector,
    };
    for i in 1..=4 {
        state.turns.insert(i, 1);
        state.labels.insert(
            i,
            VoiceLabel {
                group: 1,
                reviewed: i != 3,
                ..Default::default()
            },
        );
        if i <= 2 {
            job.by_entry.insert(i, x.clone());
            job.reviewed.insert(i, 1);
        }
    }
    assert!(job.in_review(&state, 1, 1));
    assert!(!job.in_review(&state, 3, 1));
    assert!(!job.in_review(&state, 4, 1));
    state.settings.overrides.insert(2, 33);
    assert!(!job.in_review(&state, 2, 1));
    state.settings.overrides.clear();
    for (id, name, expected) in [(1, "甲", 1), (2, "乙", 0), (2, "甲", 1), (1, "", 0)] {
        let label = state.labels.get_mut(&id).unwrap();
        label.name = name.into();
        label.manual = !name.is_empty();
        label.reference = label.manual;
        let edited = [(id, label.clone())].into();
        assert!(job.correction(&mut vault, "m", &state, &edited, id, true));
        vault = serde_json::from_slice(&serde_json::to_vec(&vault).unwrap()).unwrap();
        assert_eq!(vault.bank.people["甲"].samples.len(), 1 + expected);
        assert_eq!(vault.bank.people["乙"].samples.len(), 1);
        assert_eq!(vault.claims["m"].len(), 2 * expected);
    }
    job.cancel();
    assert!(!job.in_review(&state, 1, 1));
}

#[test]
fn review_commit_skips_missing_turns_and_preserves_undo() {
    use lc_meetings::store::RecognizedText;
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let store = MeetingStore::create(&dir, "仅部分命中").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for i in 1..=2 {
        store
            .append_recognition(
                &format!("row{i}"),
                i as f64,
                i as f64 + 0.9,
                RecognizedText {
                    text: "保留",
                    original: None,
                    speaker: Some(i),
                },
                None,
            )
            .unwrap();
    }
    let prior = store.speakers().unwrap().unwrap();
    let labels = Labels::from([(
        1,
        VoiceLabel {
            group: 3,
            ..Default::default()
        },
    )]);
    let vault = Vault::default();
    vault.save(&dir, false).unwrap();
    let mut vault = Vault::load(&dir).unwrap();
    vault.enabled = true;
    vault.save(&dir, false).unwrap();
    let mut vault = Vault::load(&dir).unwrap();
    assert!(vault.bank.finish("m", "2026", &[]));
    let fail = store.save_review_with(prior.settings.revision, &labels, |db, _| {
        vault.coupled_update(db, &dir, false, true)?;
        Err(lc_meetings::MeetingError::request_failed("injected"))
    });
    assert!(fail.is_err());
    assert_eq!(store.speakers().unwrap().unwrap(), prior);
    assert!(!Vault::load(&dir).unwrap().bank.processed.contains("m"));
    let next = store
        .save_review_with(prior.settings.revision, &labels, |db, _| {
            vault.coupled_update(db, &dir, false, true)
        })
        .unwrap();
    assert_eq!(next.labels[&1].group, 3);
    assert_eq!(prior.effective_group(2), next.effective_group(2));
    assert!(store.retry_export());
    Vault::load(&dir).unwrap().undo(&dir).unwrap();
    let restored = Vault::load(&dir).unwrap();
    assert!(!restored.enabled && restored.bank.processed.contains("m"));
    store.close().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

fn core(index: usize) -> lc_voice::Entry {
    let mut vector = vec![0.; 192];
    vector[index] = 1.;
    lc_voice::Entry {
        sample: Sample {
            id: 99,
            start: 0.,
            end: 4.,
            seconds: 4.,
            quality: 1.,
            overlap: false,
            vector,
        },
        meeting: "core".into(),
        core: true,
        support: BTreeSet::new(),
        corrected: false,
        score: 90.,
    }
}

use crate::e1_support::{LIMIT, service};
use crate::models::test_support::Scratch;

fn fixture(root: &Path, groups: &[u32]) -> PathBuf {
    let store = MeetingStore::create(&root.join("data/meetings"), "合成发言").unwrap();
    store.enable_speakers(vec![]).unwrap();
    for (i, &group) in groups.iter().enumerate() {
        let start = i as f64 * 40.;
        store
            .append_recognition(
                &format!("row{i}"),
                start,
                start + 4.,
                RecognizedText {
                    text: "原文",
                    speaker: Some(group),
                    original: None,
                },
                None,
            )
            .unwrap();
    }
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    store.directory().to_owned()
}

fn test_task(shared: &Arc<Shared>) -> Task {
    let store = shared.meeting_store().unwrap();
    let mut job = shared.voices.lock();
    job.meeting = store.metadata().unwrap().id;
    job.directory = Some(store.directory().to_owned());
    job.stop = Stop::default();
    job.busy = true;
    Task {
        anonymous: false,
        owner: Arc::downgrade(shared),
        store,
        generation: job.generation,
        stop: job.stop.clone(),
        model: shared.data.join("mock"),
        exe: shared.voice_exe(),
        revision: Vault::revision(&shared.data).unwrap(),
        bank: Default::default(),
    }
}
fn angled(id: i64, degrees: f32) -> Sample {
    let mut x = core(0).sample;
    x.id = id;
    x.start = (id - 1) as f64 * 40.;
    x.end = x.start + 4.;
    x.vector[0] = degrees.to_radians().cos();
    x.vector[1] = degrees.to_radians().sin();
    x
}
fn known_bank() -> Bank {
    let mut bank = Bank::default();
    let items = suggest(&[(1, vec![angled(1, 0.), angled(2, 10.)])].into());
    assert!(bank.enroll("a".into(), "甲".into(), "core", &items[&1]));
    bank
}

#[test]
fn correction_companion_commit_rollback_and_detach_on_the_same_connection() {
    let root = Scratch::new();
    let path = fixture(root.path(), &[1]);
    let store = MeetingStore::open(&path).unwrap();
    let old = store.speakers().unwrap().unwrap();
    let manual = VoiceLabel {
        group: 1,
        name: "甲".into(),
        manual: true,
        reference: true,
        ..Default::default()
    };
    let labels = Labels::from([(1, manual.clone())]);
    let vault = Vault {
        enabled: true,
        ..Default::default()
    };
    let check = |db: &rusqlite::Connection, expected: i64| {
        let n: i64 = db
            .query_row(
                "SELECT count(*) FROM pragma_database_list WHERE name='companion'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, expected);
    };
    let failed = store.save_corrections_with(0, &labels, |db, _| {
        check(db, 0);
        vault.coupled_save(db, root.path(), true)?;
        check(db, 1);
        Err(lc_meetings::MeetingError::request_failed(
            "rollback after both writes",
        ))
    });
    assert!(failed.is_err());
    assert_eq!(store.speakers().unwrap().unwrap(), old);
    assert!(!Vault::load(root.path()).unwrap().enabled);
    let updated = store
        .save_corrections_with(0, &labels, |db, _| {
            check(db, 0);
            vault.coupled_save(db, root.path(), true)?;
            check(db, 1);
            Ok(())
        })
        .unwrap();
    assert_eq!(updated.labels[&1], manual);
    assert!(Vault::load(root.path()).unwrap().enabled);
    store
        .update_speakers_with(updated.settings, |db, _| {
            check(db, 0);
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
}

#[test]
fn group_scope_keeps_another_reference_and_does_not_cross_namespaces() {
    let root = Scratch::new();
    let path = fixture(root.path(), &[1, 1, 1]);
    let store = MeetingStore::open(&path).unwrap();
    let group = VoiceLabel {
        group: 1,
        ..Default::default()
    };
    store
        .save_review_with(0, &[(1, group.clone()), (2, group)].into(), |_, _| Ok(()))
        .unwrap();
    store.close().unwrap();
    let (desktop, _) = service(root.path(), Default::default());
    let id = desktop.open_meeting(&path).unwrap().metadata.id;
    let correct = |entry, revision, scope: &str, name: &str| {
        desktop.voice_action(
            "speakers.correct",
            json!({"meeting_id":id,"entry_id":entry,"revision":revision,"scope":scope,"name":name})
                .as_object()
                .unwrap(),
        )
    };
    correct(2, 1, "entry", "王五").unwrap();
    let s = correct(1, 2, "group", "张三").unwrap();
    assert_eq!(s["labels"]["2"]["name"], "王五");
    assert_eq!(s["labels"]["2"]["reference"], true);
    assert!(s["labels"]["3"].is_null());
    assert!(correct(2, 3, "group", "张三").is_err());
    desktop.close().unwrap();
    let text = fs::read_to_string(path.join("transcript.md")).unwrap();
    assert!(text.contains("张三：") && text.contains("王五：") && text.contains("发言人 1："));
}

#[test]
fn hint_competes_with_profiles_and_live_confirmation_excludes_binding_or_distant_speech() {
    let bank = known_bank();
    let mut s = Speakers::default();
    s.turns.insert(1, 1);
    s.settings.bindings.insert(1, "甲".into());
    let mut index = LiveEvidence::default();
    index.observe(1, "甲".into(), Some("甲".into()));
    index.refresh(&s);
    let samples = [(1, angled(1, 37.))].into();
    let x = angled(2, 25.);
    assert!(
        live_label(&bank, &index, &samples, &x, 2, Some("甲"), true)
            .name
            .is_empty()
    );
    index.by_name.insert("甲".into(), vec![1]);
    assert_eq!(
        live_label(&bank, &index, &samples, &x, 2, Some("甲"), true).name,
        "甲"
    );
    let distant = [(1, angled(1, 108.))].into();
    assert!(
        live_label(&bank, &index, &distant, &x, 2, Some("甲"), true)
            .name
            .is_empty()
    );
    index.references.insert(1, "乙".into());
    assert_eq!(
        reference_match(&bank, &index.references, &samples, &x),
        None
    );
    assert_eq!(
        reference_match(&bank, &index.references, &distant, &angled(2, 104.)),
        Some(("乙".into(), true))
    );
    s.settings.participants = vec!["甲".into()];
    s.labels.insert(
        1,
        VoiceLabel {
            name: "乙".into(),
            manual: true,
            reference: true,
            ..Default::default()
        },
    );
    assert!(reference_index(&s).is_empty());
}

#[test]
fn delayed_live_result_uses_latest_binding_and_revision() {
    let root = Scratch::new();
    let path = fixture(root.path(), &[1, 3]);
    let (desktop, _) = service(root.path(), Default::default());
    let m = desktop.open_meeting(&path).unwrap();
    let mut task = test_task(&desktop.shared);
    task.bank = known_bank();
    let mut index = LiveEvidence::default();
    let s = m.speakers.unwrap();
    index.refresh(&s);
    let mut edit = s.settings;
    edit.participants = vec!["甲".into()];
    edit.bindings.insert(1, "甲".into());
    desktop.update_speakers(&m.metadata.id, edit).unwrap();
    let first = angled(1, 26.);
    task.publish_live(&first, &mut index, &BTreeMap::new())
        .unwrap();
    task.publish_live(&angled(2, 38.), &mut index, &[(1, first)].into())
        .unwrap();
    let s = task.store.speakers().unwrap().unwrap();
    assert_eq!(s.settings.revision, 1);
    assert!(!s.labels.contains_key(&1));
    assert_eq!(s.labels[&2].group, 3);
    assert_eq!(s.labels[&2].suggestion, "甲");
    assert_eq!(index.revision, Some(1));
    let writer = MeetingStore::open(&path).unwrap();
    let mut edit = writer.speakers().unwrap().unwrap().settings;
    edit.bindings.insert(3, "甲".into());
    writer.update_speakers(edit).unwrap();
    writer.close().unwrap();
    task.publish_live(&angled(2, 38.), &mut index, &BTreeMap::new())
        .unwrap();
    assert_eq!(index.revision, Some(2));
    assert_eq!(
        desktop
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .speakers
            .unwrap()
            .settings
            .revision,
        2
    );
    drop(task);
    desktop.close().unwrap();
}

#[test]
fn source_owner_can_enroll_two_people_but_duplicate_import_cannot_learn() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    let sh = &desktop.shared;
    let source =
        json!({"identity":"synthetic-file","change_time":12,"language":"zh","path":"unused.wav"})
            .to_string();
    let mut vault = Vault {
        enabled: true,
        ..Default::default()
    };
    let mut owner = String::new();
    for round in 0..2 {
        let store = MeetingStore::create_file(&sh.meetings, "合成文件").unwrap();
        store.bind_file(&source, None).unwrap();
        let id = store.metadata().unwrap().id;
        store.enable_speakers(vec![]).unwrap();
        store.set_status("ended", true).unwrap();
        store.close().unwrap();
        desktop.open_meeting(store.directory()).unwrap();
        let mut job = sh.voices.lock();
        job.meeting = id.clone();
        let generation = job.generation;
        job.picks = suggest(
            &[
                (1, vec![angled(1, 0.), angled(2, 12.)]),
                (2, vec![angled(3, 120.), angled(4, 130.)]),
            ]
            .into(),
        );
        drop(job);
        if round == 0 {
            owner = id.clone();
            vault.save(&sh.data, true).unwrap();
        }
        for (g, name, ids) in [(1, "甲", vec![1, 2]), (2, "乙", vec![3, 4])] {
            let revision = Vault::revision(&sh.data).unwrap();
            let enroll=desktop.voice_action("voiceprints.enroll",json!({
                "meeting_id":id,"revision":revision,"group":g,"name":name,"ids":ids,"generation":generation
            }).as_object().unwrap());
            if round == 0 {
                enroll.unwrap();
            } else {
                assert!(enroll.unwrap_err().message.contains("此录音已在另一场会议"));
            }
        }
        vault = Vault::load(&sh.data).unwrap();
        assert_eq!(vault.sources["synthetic-file"], owner);
        assert_eq!(vault.bank.people.len(), 2);
        if round == 1 {
            assert!(!vault.bank.processed.contains(&id));
            // Simulate the old version marking both meetings processed.
            vault.bank.processed.insert(id.clone());
            vault.claims.insert(id.clone(), Default::default());
            let mut s = Speakers::default();
            s.labels.insert(
                5,
                VoiceLabel {
                    manual: true,
                    reference: true,
                    name: "甲".into(),
                    ..Default::default()
                },
            );
            let owns = vault
                .first_source(&id, &sh.meeting_store().unwrap())
                .unwrap();
            assert!(!owns);
            let mut job = sh.voices.lock();
            job.by_entry.insert(5, angled(5, 32.));
            assert!(!job.correction(&mut vault, &id, &s, &s.labels, 5, owns));
            assert!(vault.bank.people.values().all(|p| p.samples.len() == 2));
        }
    }
    desktop.close().unwrap();
}

#[test]
fn replacing_a_nominee_drops_only_stale_claims_and_reaffirming_preserves_support() {
    let mut v = Vault {
        bank: known_bank(),
        enabled: true,
        ..Default::default()
    };
    v.bank.finish("m", "1", &[(angled(1, 62.), None)]);
    v.claims
        .insert("m".into(), [(1, "a".into()), (3, "a".into())].into());
    v.votes.insert("m".into(), [3].into());
    let mut job = Voices {
        meeting: "m".into(),
        ..Default::default()
    };
    job.by_entry.insert(1, angled(1, 62.));
    job.by_entry.insert(2, angled(2, 32.));
    let mut state = Speakers::default();
    state.labels.insert(
        2,
        VoiceLabel {
            name: "甲".into(),
            reference: true,
            manual: true,
            ..Default::default()
        },
    );
    assert!(job.correction(&mut v, "m", &state, &state.labels, 2, true));
    assert_eq!(v.claims["m"], [(2, "a".into()), (3, "a".into())].into());
    v.bank.finish("n", "2", &[(angled(4, 42.), None)]);
    assert!(!job.correction(&mut v, "m", &state, &state.labels, 2, true));
    assert!(!v.revoke("m", [1].into_iter()));
    assert!(v.bank.people["a"].samples[2].support.contains("n"));
    assert!(v.revoke("m", [3].into_iter()));
}

fn model_placeholders(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    for (file, len) in [
        ("campplus.onnx", 28281139),
        ("segmentation.onnx", 5992913),
        ("eres2net.onnx", 39593762),
    ] {
        fs::File::create_new(dir.join(file))
            .unwrap()
            .set_len(len)
            .unwrap();
    }
}

#[test]
fn missing_component_keeps_meeting_and_reports_failure_even_with_complete_model_sizes() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    let dir = root.path().join("placeholders");
    model_placeholders(&dir);
    assert!(models(&dir, true));
    *desktop.shared.hooks.voice_exe.lock() = Some(root.path().join("missing-worker.exe"));
    Vault {
        enabled: true,
        models: Some(dir),
        ..Default::default()
    }
    .save(&desktop.shared.data, true)
    .unwrap();
    let mut request = crate::e1_support::file_request(root.path());
    request.participants = Some(vec![]);
    desktop.start(request).unwrap();
    assert!(desktop.wait(LIMIT));
    let m = desktop.snapshot().unwrap().meeting.unwrap();
    let list = desktop
        .voice_action("voiceprints.list", &Default::default())
        .unwrap();
    assert_eq!(list["meeting"], m.metadata.id);
    for key in ["runtime_ready", "ready", "full", "busy"] {
        assert_eq!(list[key], false);
    }
    assert!(list["status"].as_str().unwrap().contains("组件"));
    assert!(events.try_iter().any(|e| e.name == "meeting.voice.status"
        && e.payload["meeting_id"] == m.metadata.id
        && e.payload["status"] == list["status"]));
    assert_eq!(m.entries.len(), 3);
    let exists = root.path().join("component-placeholder");
    fs::write(&exists, b"placeholder").unwrap();
    *desktop.shared.hooks.voice_exe.lock() = Some(exists);
    let mut vault = Vault::load(&desktop.shared.data).unwrap();
    vault.models = Some(root.path().join("missing-models"));
    vault.save(&desktop.shared.data, true).unwrap();
    let mut request = crate::e1_support::file_request(root.path());
    request.participants = Some(vec![]);
    desktop.start(request).unwrap();
    assert!(desktop.wait(LIMIT));
    let id = desktop.snapshot().unwrap().meeting.unwrap().metadata.id;
    let list = desktop
        .voice_action("voiceprints.list", &Default::default())
        .unwrap();
    assert_eq!(list["meeting"], id);
    assert_eq!(list["runtime_ready"], true);
    assert_eq!(list["ready"], false);
    assert!(list["status"].as_str().unwrap().contains("模型"));
    assert!(
        events
            .try_iter()
            .any(|e| e.name == "meeting.voice.status" && e.payload["meeting_id"] == id)
    );
    desktop.close().unwrap();
}

struct Synthetic {
    clips: std::collections::VecDeque<Option<Vec<f32>>>,
    ranges: Vec<(f64, f64)>,
}
impl Extractor for Synthetic {
    fn vector_for_clip(&mut self, _: &[f32]) -> std::io::Result<Option<Vec<f32>>> {
        self.clips
            .pop_front()
            .ok_or_else(|| std::io::Error::other("broken pipe"))
    }
    fn segments(
        &mut self,
        _: &[f32],
        progress: &mut dyn FnMut(u32, u32),
    ) -> std::io::Result<Vec<(f64, f64)>> {
        progress(1, 2);
        progress(2, 2);
        Ok(self.ranges.clone())
    }
}
fn quiet_fixture() -> Vec<f32> {
    (0..64000)
        .map(|i| {
            if i % 16000 < 3200 {
                0.
            } else if i % 2 == 0 {
                0.25
            } else {
                -0.25
            }
        })
        .collect()
}

#[test]
fn cached_review_survives_bad_frame_and_skips_known_profile_in_enrollment() {
    let root = Scratch::new();
    let path = fixture(root.path(), &[1, 1, 1]);
    let (desktop, _) = service(root.path(), Default::default());
    desktop.open_meeting(&path).unwrap();
    let mut task = test_task(&desktop.shared);
    task.bank = known_bank();
    let entries = task.store.entries(0, None).unwrap();
    let (tx, rx) = bounded(3);
    for e in entries {
        tx.send((e, quiet_fixture(), false)).unwrap();
    }
    drop(tx);
    let mut w = Synthetic {
        ranges: vec![],
        clips: [
            None,
            Some(angled(2, 22.).vector),
            Some(angled(3, 34.).vector),
        ]
        .into(),
    };
    task.run_with(rx, &mut w).unwrap();
    assert!(w.clips.is_empty());
    let s = task.store.speakers().unwrap().unwrap();
    assert!(!s.labels.contains_key(&1));
    assert_eq!(s.labels[&2].name, "甲");
    assert_eq!(s.labels[&3].name, "甲");
    assert!(desktop.shared.voices.lock().picks.is_empty());
    assert!(sample(&mut w, 5, 0., 4., &quiet_fixture(), false).is_err());
    drop(task);
    desktop.close().unwrap();
}

#[test]
fn full_review_clears_proven_conflict_only_and_skips_bad_segments_and_crops() {
    use lc_meetings::recordings::MeetingRecording;
    let root = Scratch::new();
    let path = fixture(root.path(), &[1, 2, 3, 4]);
    let store = MeetingStore::open(&path).unwrap();
    let old = VoiceLabel {
        group: 1,
        name: "旧姓名".into(),
        ..Default::default()
    };
    store
        .save_review_with(
            0,
            &[
                (1, old.clone()),
                (2, old.clone()),
                (3, old.clone()),
                (4, old.clone()),
            ]
            .into(),
            |_, _| Ok(()),
        )
        .unwrap();
    let human = VoiceLabel {
        manual: true,
        reference: true,
        name: "人工".into(),
        ..old
    };
    store
        .save_corrections_with(1, &[(3, human)].into(), |_, _| Ok(()))
        .unwrap();
    store.close().unwrap();
    let wav = MeetingRecording::new(&path, Arc::new(|e| panic!("{e}")), None);
    let data: Vec<_> = as_pcm(&quiet_fixture())
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();
    for _ in 0..31 {
        wav.append_pcm(&data);
    }
    wav.finish();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.open_meeting(&path).unwrap();
    let task = test_task(&desktop.shared);
    model_placeholders(&task.model);
    let mut w = Synthetic {
        ranges: vec![
            (0., 2.),
            (2., 4.),
            (40., 44.),
            (80., 82.),
            (82., 84.),
            (120., 124.),
        ],
        clips: [
            Some(angled(1, 0.).vector),
            Some(angled(2, 110.).vector),
            None,
            Some(angled(3, 0.).vector),
            Some(angled(4, 110.).vector),
            Some(angled(5, 15.).vector),
            None,
        ]
        .into(),
    };
    task.review(&mut w, BTreeMap::new()).unwrap();
    assert!(w.clips.is_empty());
    let s = task.store.speakers().unwrap().unwrap();
    assert!(s.labels[&1].name.is_empty());
    assert_eq!(s.labels[&1].group, 0);
    assert_eq!(s.labels[&2].name, "旧姓名");
    assert_eq!(s.labels[&2].group, 1);
    assert_eq!(s.labels[&3].name, "人工");
    assert!(s.labels[&3].manual && s.labels[&3].reference);
    assert!(s.labels[&4].group > 1);
    assert_eq!(
        task.store
            .content("transcript")
            .unwrap()
            .matches("旧姓名：")
            .count(),
        1
    );
    drop(task);
    desktop.close().unwrap();
}

#[test]
fn analysis_blocks_retention_and_deletion_and_joins_while_commit_waits() {
    use lc_meetings::recordings::MeetingRecording;
    let root = Scratch::new();
    let path = fixture(root.path(), &[1]);
    let recording = MeetingRecording::new(&path, Arc::new(|e| panic!("{e}")), None);
    recording.append_pcm(&[0, 0]);
    recording.finish();
    let (desktop, events) = service(root.path(), Default::default());
    let id = desktop.open_meeting(&path).unwrap().metadata.id;
    let sh = &desktop.shared;
    let task = test_task(sh);
    assert_eq!(
        desktop
            .preview_recording_retention("none", 5)
            .unwrap()
            .deletion_count,
        0
    );
    desktop
        .configure_recording_retention("none", 5, None)
        .unwrap();
    assert!(recording.path().is_file());
    assert!(
        desktop
            .delete_meeting(&path)
            .unwrap_err()
            .message
            .contains("请先停止识别，再删除会议")
    );
    assert!(path.join("meeting.sqlite3").is_file());
    let owner = lc_meetings::ownership::try_acquire(&path.join(".lc-recording.lock"))
        .unwrap()
        .unwrap();
    assert!(
        audio(&task.store, &task, &[])
            .unwrap_err()
            .message
            .contains("使用中")
    );
    drop(owner);
    let generation = task.generation;
    let (tx, rx) = bounded(1);
    let stop = task.stop.clone();
    sh.voices.lock().worker = Some(thread::spawn(move || {
        while !task.is_set() {
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(15));
        tx.send(()).unwrap();
    }));
    desktop
        .voice_action(
            "speakers.cancel",
            json!({"meeting_id":id,"generation":generation})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert!(stop.stopped());
    assert!(rx.try_recv().is_ok());
    assert!(
        events
            .try_iter()
            .any(|e| e.name == "meeting.voice.status" && e.payload["busy"] == false)
    );
    assert_eq!(
        desktop
            .preview_recording_retention("none", 5)
            .unwrap()
            .deletion_count,
        1
    );
    let other = sh.analysis_lease(&path).unwrap();
    assert!(
        desktop
            .delete_meeting(&path)
            .unwrap_err()
            .message
            .contains("其他进程")
    );
    assert!(path.join("meeting.sqlite3").is_file());
    drop(other);
    // Holding the command lock here simulates the exact cancel-vs-commit inversion.
    let guard = sh.commands.lock();
    let task = test_task(sh);
    let (tx, rx) = bounded(1);
    sh.voices.lock().worker = Some(thread::spawn(move || {
        tx.send(()).unwrap();
        assert!(task.commit(false, |_| panic!("stale commit")).is_err());
    }));
    rx.recv_timeout(LIMIT).unwrap();
    sh.stop_voices(true);
    drop(guard);
    let task = test_task(sh);
    let (tx, rx) = bounded(1);
    sh.voices.lock().worker = Some(thread::spawn(move || {
        while !task.is_set() {
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(15));
        tx.send(()).unwrap();
    }));
    desktop.close().unwrap();
    assert!(rx.try_recv().is_ok());
    assert!(sh.voices.lock().worker.is_none());
}

#[test]
fn queue_overflow_reports_skipped_turns_without_losing_the_terminal_status() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Default::default());
    let path = fixture(root.path(), &[1]);
    let id = desktop.open_meeting(&path).unwrap().metadata.id;
    let sh = &desktop.shared;
    let task = test_task(sh);
    let (tx, _rx) = bounded(1);
    sh.voices.lock().tx = Some(tx);
    let entries = task.store.entries(0, None).unwrap();
    for _ in 0..2 {
        sh.queue_voice(Some(entries[0].clone()), Some(vec![0.; 400]), None);
    }
    let event = events
        .try_iter()
        .find(|e| e.name == "meeting.voice.status")
        .unwrap();
    assert_eq!(event.payload["meeting_id"], id);
    assert!(
        event.payload["status"]
            .as_str()
            .unwrap()
            .contains("跳过 1 段")
    );
    task.message("发言人识别完成");
    let list = desktop
        .voice_action("voiceprints.list", &Default::default())
        .unwrap();
    assert!(
        list["status"]
            .as_str()
            .unwrap()
            .contains("发言人识别完成 · 实时识别已跳过 1 段")
    );
    drop(task);
    desktop.close().unwrap();
}

#[test]
fn conflicting_single_reference_cannot_overwrite_offline_consensus_or_make_a_vote() {
    let root = Scratch::new();
    let path = fixture(root.path(), &[1, 1, 1, 1]);
    let store = MeetingStore::open(&path).unwrap();
    let bad = VoiceLabel {
        manual: true,
        reference: true,
        name: "乙".into(),
        group: 1,
        ..Default::default()
    };
    store
        .save_corrections_with(0, &[(1, bad)].into(), |_, _| Ok(()))
        .unwrap();
    store.close().unwrap();
    let (desktop, _) = service(root.path(), Default::default());
    let m = desktop.open_meeting(&path).unwrap();
    let mut bank = known_bank();
    let picks = suggest(&[(2, vec![angled(1, 120.), angled(2, 133.)])].into());
    assert!(bank.enroll("b".into(), "乙".into(), "core", &picks[&2]));
    Vault {
        bank: bank.clone(),
        enabled: true,
        ..Default::default()
    }
    .save(&desktop.shared.data, true)
    .unwrap();
    let mut task = test_task(&desktop.shared);
    task.bank = bank;
    let rows = vec![
        angled(1, 36.),
        angled(2, 20.),
        angled(3, 30.),
        angled(4, 43.),
    ];
    let mut w = Synthetic {
        clips: Default::default(),
        ranges: vec![],
    };
    task.analyze(
        &mut w,
        &task.store.entries(0, None).unwrap(),
        rows,
        None,
        None,
    )
    .unwrap();
    let after = task.store.speakers().unwrap().unwrap();
    assert!(after.labels[&1].manual);
    assert_eq!(after.labels[&1].name, "乙");
    for i in 2..=4 {
        assert_eq!(after.labels[&i].name, "甲");
    }
    let v = Vault::load(&desktop.shared.data).unwrap();
    assert_eq!(v.bank.people["b"].samples.len(), 2);
    assert_eq!(v.bank.people["a"].samples.len(), 3);
    assert!(!v.claims[&m.metadata.id].contains_key(&1));
    drop(task);
    desktop.close().unwrap();
}

#[test]
fn first_enrollment_marks_crossing_clip_in_remaining_group_and_allows_safe_pair() {
    let root = Scratch::new();
    let (desktop, _) = service(root.path(), Default::default());
    let sh = &desktop.shared;
    let store = MeetingStore::create(&sh.meetings, "跨句片段").unwrap();
    let id = store.metadata().unwrap().id;
    store.enable_speakers(vec![]).unwrap();
    for (key, start, end) in [("1", 80., 82.), ("2", 82., 125.)] {
        store
            .append_recognition(
                key,
                start,
                end,
                lc_meetings::store::RecognizedText {
                    text: "测试发言",
                    original: None,
                    speaker: Some(0),
                },
                None,
            )
            .unwrap();
    }
    let label = |group| VoiceLabel {
        group,
        ..Default::default()
    };
    store
        .save_labels(0, &[(1, label(2)), (2, label(1))].into(), false, true)
        .unwrap();
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    desktop.open_meeting(store.directory()).unwrap();
    let vault = Vault {
        enabled: true,
        ..Default::default()
    };
    vault.save(&sh.data, true).unwrap();
    let generation = {
        let mut job = sh.voices.lock();
        job.meeting = id.clone();
        job.reviewed = [(1, 2), (2, 1)].into();
        job.picks = suggest(
            &[
                (1, vec![angled(4, 120.), angled(5, 130.)]),
                (2, vec![angled(1, 0.), angled(2, 12.), angled(3, 24.)]),
            ]
            .into(),
        );
        job.generation
    };
    let enroll = |group, name: &str, ids: Vec<i64>| {
        let revision = Vault::revision(&sh.data).unwrap();
        let params = json!({
            "meeting_id":id,"revision":revision,"group":group,"name":name,"ids":ids,"generation":generation
        });
        desktop.voice_action("voiceprints.enroll", params.as_object().unwrap())
    };
    let list = || {
        desktop
            .voice_action("voiceprints.list", &Default::default())
            .unwrap()
    };
    enroll(1, "甲", vec![4, 5]).unwrap();
    let pending = list();
    assert!(pending["status"].as_str().unwrap().contains("1 组"));
    let clips = pending["groups"][0]["items"].as_array().unwrap();
    assert_eq!(clips.len(), 3);
    for clip in clips {
        if clip["id"] == 3 {
            assert_eq!(clip["assigned"], json!([{"name":"甲","start":82.0}]));
        } else {
            assert_eq!(clip["assigned"], json!([]));
        }
    }
    let error = enroll(2, "乙", vec![1, 2, 3]).unwrap_err();
    assert!(error.message.contains("00:01:20") && error.message.contains("00:01:22"));
    assert_eq!(list()["revision"], pending["revision"]);
    enroll(2, "乙", vec![1, 2]).unwrap();
    let done = list();
    assert_eq!(done["groups"], json!([]));
    assert_eq!(done["people"].as_array().unwrap().len(), 2);
    assert_eq!(done["status"], "发言人识别完成");
    desktop.close().unwrap();
}

#[cfg(windows)]
#[test]
fn recover_only_review_intervals_after_switch_without_repeating_learning() {
    review_after_switch(false)
}

#[cfg(windows)]
#[test]
fn enrollment_removes_restored_recommendations() {
    review_after_switch(true)
}

#[cfg(windows)]
fn review_after_switch(enroll: bool) {
    use lc_meetings::recordings::MeetingRecording;
    let root = Scratch::new();
    let path = fixture(root.path(), &[1, 1]);
    let wav = MeetingRecording::new(&path, Arc::new(|e| panic!("{e}")), None);
    let data: Vec<_> = as_pcm(&quiet_fixture())
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect();
    for _ in 0..11 {
        wav.append_pcm(&data);
    }
    wav.finish();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.open_meeting(&path).unwrap();
    let task = test_task(&desktop.shared);
    task.store.set_status("interrupted", false).unwrap();
    model_placeholders(&task.model);
    let pair = || [Some(angled(1, 0.).vector), Some(angled(2, 15.).vector)];
    let mut w = Synthetic {
        ranges: vec![(0., 4.), (40., 44.)],
        clips: pair().into_iter().chain(pair()).collect(),
    };
    task.review(&mut w, BTreeMap::new()).unwrap();
    assert_eq!(task.store.metadata().unwrap().status, "interrupted");
    let raw = task.store.review_index().unwrap().unwrap();
    assert!(task.store.has_review_index().unwrap());
    assert!(
        restore::remaining(&raw, &BTreeSet::new())
            .unwrap()
            .is_none()
    );
    assert!(!raw.contains("vector") && !raw.contains("原文") && !raw.contains("name"));
    let revision = task.store.speakers().unwrap().unwrap().settings.revision;
    drop(task);
    desktop.shared.stop_voices(true);
    desktop.open_meeting(&fixture(root.path(), &[2])).unwrap();
    desktop.open_meeting(&path).unwrap();
    let task = test_task(&desktop.shared);
    let mut w = Synthetic {
        ranges: vec![],
        clips: pair().into(),
    };
    task.restore_with(&mut w).unwrap();
    {
        let job = desktop.shared.voices.lock();
        assert_eq!(job.picks.len(), 1);
        assert_eq!(job.clips.len(), 2);
        assert!(job.by_entry.is_empty());
        assert_eq!(job.restored_links.len(), 2);
    }
    assert_eq!(
        task.store.speakers().unwrap().unwrap().settings.revision,
        revision
    );
    assert_eq!(
        Vault::revision(&desktop.shared.data).unwrap(),
        task.revision
    );
    if enroll {
        let data = &desktop.shared.data;
        let mut vault = Vault::load(data).unwrap();
        vault.enabled = true;
        vault.save(data, false).unwrap();
        let params = {
            let mut job = desktop.shared.voices.lock();
            job.busy = false;
            let (group, items) = job.picks.first_key_value().unwrap();
            json!({"meeting_id":job.meeting,"generation":job.generation,"revision":Vault::revision(data).unwrap(),
                "group":group,"name":"测试甲","ids":items.iter().map(|p| p.clip.id).collect::<Vec<_>>()})
        };
        desktop
            .voice_action("voiceprints.enroll", params.as_object().unwrap())
            .unwrap();
        assert!(!task.store.has_review_index().unwrap());
        assert!(desktop.shared.voices.lock().clips.is_empty());
        assert!(
            task.store
                .speakers()
                .unwrap()
                .unwrap()
                .labels
                .values()
                .all(|l| l.name == "测试甲")
        );
        drop(task);
        desktop.close().unwrap();
        return;
    }
    let file = recording_path(task.store.directory()).unwrap().unwrap();
    let copy = path.join("copy.wav");
    fs::copy(&file, &copy).unwrap();
    fs::rename(copy, file).unwrap();
    assert!(
        task.restore_with(&mut w)
            .unwrap_err()
            .message
            .contains("原录音")
    );
    drop(task);
    desktop.close().unwrap();
}

#[test]
fn dual_same_interval_uses_separate_audio_and_groups() {
    let root = Scratch::new();
    let store = MeetingStore::create(&root.path().join("data/meetings"), "双路合成会议").unwrap();
    for key in ["live:mic:0", "live:system:1"] {
        store
            .append_recognition(
                key,
                0.,
                4.,
                RecognizedText {
                    text: "同时发言",
                    speaker: None,
                    original: None,
                },
                None,
            )
            .unwrap();
    }
    let dir = store.directory().to_owned();
    store.set_status("ended", true).unwrap();
    store.close().unwrap();
    let wav = MeetingRecording::new(&dir, Arc::new(|e| panic!("{e}")), None);
    let data: Vec<_> = as_pcm(&quiet_fixture())
        .into_iter()
        .flat_map(|x| [x, -x].into_iter().flat_map(i16::to_le_bytes))
        .collect();
    wav.append_stereo(&data);
    wav.finish();
    let (desktop, _) = service(root.path(), Default::default());
    desktop.open_meeting(&dir).unwrap();
    let mut task = test_task(&desktop.shared);
    task.anonymous = true;
    model_placeholders(&task.model);
    let entries = task.store.entries(0, None).unwrap();
    let (channels, _) = audio(&task.store, &task, &entries).unwrap().unwrap();
    assert!(channels.for_clip(2)[6000] > 0.2 && channels.for_clip(3)[6000] < -0.2);
    let mut w = Synthetic {
        ranges: vec![(0., 4.)],
        clips: (0..4).map(|i| Some(angled(i, 0.).vector)).collect(),
    };
    task.review(&mut w, BTreeMap::new()).unwrap();
    let s = task.store.speakers().unwrap().unwrap();
    assert_eq!(s.sources[&1], TurnSource::Microphone);
    assert_eq!(s.sources[&2], TurnSource::System);
    assert_ne!(s.labels[&1].group, s.labels[&2].group);
    assert!(desktop.shared.voices.lock().picks.is_empty());
}

#[test]
fn borderline_reference_is_only_a_suggestion_even_with_many_similar_examples() {
    let bank = Bank::default();
    let mut index = LiveEvidence::default();
    let mut samples = BTreeMap::new();
    for id in 1..=11 {
        index.references.insert(id, "小李".into());
        samples.insert(id, angled(id, 0.));
    }
    let weak = live_label(&bank, &index, &samples, &angled(20, 52.), 1, None, false);
    assert_eq!(weak.group, 1);
    assert!(weak.name.is_empty());
    assert_eq!(weak.suggestion, "小李");
    let strong = live_label(&bank, &index, &samples, &angled(21, 35.), 2, None, false);
    assert_eq!(strong.name, "小李");
    index.references.retain(|&k, _| k == 1);
    let one = live_label(&bank, &index, &samples, &angled(22, 35.), 1, None, false);
    assert!(one.name.is_empty());
    assert_eq!(one.suggestion, "小李");
    let clear = live_label(&bank, &index, &samples, &angled(23, 15.), 1, None, false);
    assert_eq!(clear.name, "小李");
}

#[test]
fn manual_boundary_splits_only_the_edited_audio_lane() {
    let item = TranscriptEntry {
        id: 42,
        source_key: "live:system:1:cut:a".into(),
        start_seconds: 2.5,
        end_seconds: 4.,
        text: "后句".into(),
    };
    let rows = [item];
    for lane in [None, Some(1)] {
        assert_eq!(
            respect_cuts(vec![(1., 4.), (2., 3.)], &rows, lane),
            [(1., 2.5), (2., 2.5), (2.5, 4.), (2.5, 3.)]
        );
    }
    assert_eq!(respect_cuts(vec![(1., 4.)], &rows, Some(0)), [(1., 4.)]);
    assert_eq!(
        respect_cuts(vec![(1., 2.5), (2.5, 4.)], &rows, None),
        [(1., 2.5), (2.5, 4.)]
    );
}
