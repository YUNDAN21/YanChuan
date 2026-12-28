use lc_voice::*;
fn sample(i: i64, a: f32) -> Sample {
    let mut vector = vec![0.; 192];
    vector[0] = a.to_radians().cos();
    vector[1] = a.to_radians().sin();
    Sample {
        id: i,
        start: 40. * i as f64,
        end: 40. * i as f64 + 4.,
        seconds: 4.,
        quality: 1.,
        vector,
        overlap: false,
    }
}
#[test]
fn score_capacity_and_protected_cores_survive_repeated_sessions() {
    let mut b = bank();
    for i in 1..=36 {
        let m = format!("m{i}");
        let d = format!("{i:03}");
        let t = (i * 7 % 44) as f32;
        let s = sample(100 + i, 25. + t);
        b.finish(&m, &d, &[(s, Some("k".into()))]);
        let samples = &b.people["k"].samples;
        assert_eq!(samples.iter().filter(|s| s.core).count(), 3);
        assert!(samples.iter().filter(|s| s.trusted()).count() <= 10);
        assert!(samples.iter().filter(|s| !s.trusted()).count() <= 4);
        assert!(samples.iter().all(|e| e.support.len() <= 2));
    }
    assert!(b.people["k"].samples.iter().any(|e| !e.core && e.trusted()));
}

fn bank() -> Bank {
    let mut b = Bank::default();
    let groups = [(1, vec![sample(0, 0.), sample(1, 10.), sample(2, 20.)])].into();
    assert!(b.enroll("k".into(), "甲".into(), "m0", &suggest(&groups)[&1]));
    b.latest = "0".into();
    b
}
#[test]
fn evidence_is_chronological() {
    let mut b = bank();
    assert!(b.finish("m1", "1", &[(sample(3, 32.), None)]));
    assert!(!b.finish("m1", "2", &[(sample(4, 41.), None)]));
    assert!(!b.finish("old", "0", &[(sample(4, 41.), None)]));
    assert!(b.finish("m2", "2", &[(sample(4, 41.), None)]));
    assert!(!b.people["k"].samples[3].trusted());
    assert!(b.finish("m3", "3", &[(sample(5, 50.), None)]));
    assert!(b.people["k"].samples[3].trusted());
    b.retract("m2");
    assert!(!b.people["k"].samples[3].trusted());
}
#[test]
fn feedback_prioritizes_clean_manual_only() {
    let mut b = bank();
    let mut overlap = sample(8, 65.);
    overlap.overlap = true;
    assert!(b.finish(
        "m1",
        "1",
        &[
            (sample(3, 33.), None),
            (sample(4, 43.), Some("k".into())),
            (overlap, Some("k".into()))
        ]
    ));
    let e = &b.people["k"].samples[3];
    assert!(e.corrected);
    assert_eq!(e.sample.id, 4);
    let before = b.identify(&sample(7, 72.));
    b.retract("m1");
    assert_eq!(before.similarity, b.identify(&sample(7, 72.)).similarity);
}
#[test]
fn shortlist_rejects_unusable_audio() {
    let mut x = sample(0, 5.);
    x.overlap = true;
    let mut y = sample(1, 11.);
    y.seconds = 1.;
    assert!(suggest(&[(1, vec![x, y, sample(2, 8.)])].into()).is_empty());
    assert_eq!(quality(&[0.; 16000]), (0., 0.));
    assert_eq!(quality(&[1.; 16000]), (0., 0.));
}
#[test]
fn late_feedback_never_votes_twice_or_replaces_seeds() {
    let mut b = bank();
    b.finish("m1", "1", &[(sample(3, 35.), None)]);
    b.retract_people("m1", &["k".to_string()].into());
    assert!(b.nominate("k", "m1", &sample(4, 43.)));
    assert!(!b.nominate("k", "m0", &sample(4, 48.)));
    assert_eq!(b.people["k"].samples.len(), 4);
    assert!(!b.finish("m1", "2", &[(sample(5, 50.), None)]));
    b.finish("m2", "2", &[(sample(5, 43.), None)]);
    assert!(b.people["k"].samples[3].support.is_empty());
    b.finish("m3", "3", &[(sample(6, 51.), None)]);
    assert_eq!(b.people["k"].samples[3].support.len(), 1);
    b.finish("m4", "4", &[(sample(7, 60.), None)]);
    assert!(b.people["k"].samples[3].trusted());
}
#[test]
fn candidates_do_not_vote_or_duplicate() {
    let mut b = bank();
    let check = sample(4, 35.);
    let score = b.identify(&check);
    b.finish("m1", "1", &[(sample(3, 35.), None)]);
    assert_eq!(score.eligible, b.identify(&check).eligible);
    b.finish("m2", "2", &[(check, None)]);
    assert_eq!(b.people["k"].samples.len(), 4);
}
#[test]
fn speakers_separate_without_number_hint() {
    let rows: Vec<_> = (0..60)
        .map(|i| sample(i, if i % 2 == 0 { 0. } else { 100. } + (i % 9) as f32 * 0.6))
        .collect();
    let labels = cluster(
        &rows.iter().map(|s| s.vector.as_slice()).collect::<Vec<_>>(),
        &|| false,
    )
    .unwrap();
    assert_ne!(labels[0], labels[1]);
    for (i, v) in labels.iter().enumerate() {
        assert_eq!(*v, labels[i % 2]);
    }
    assert!(
        cluster(
            &rows.iter().map(|s| s.vector.as_slice()).collect::<Vec<_>>(),
            &|| true
        )
        .is_none()
    );
}

#[test]
fn replay_with_a_new_id_does_not_support_another_candidate() {
    let sequence = [(35., 0), (35., 0), (35., 0), (43., 1), (43., 1), (51., 2)];
    for manual in [None, Some("k".to_owned())] {
        let mut b = bank();
        for (i, (angle, expected)) in sequence.into_iter().enumerate() {
            let m = (i + 1).to_string();
            let item = (sample(10 + i as i64, angle), manual.clone());
            assert!(b.finish(&format!("m{m}"), &m, &[item]));
            let entry = b.people["k"].samples.iter().find(|e| e.sample.id == 10).unwrap();
            assert_eq!(entry.support.len(), expected);
        }
    }
}

#[test]
fn corrected_voice_must_match_and_be_scored_against_the_bank() {
    let mut b = bank();
    let other = suggest(&[(2, vec![sample(3, 95.), sample(4, 105.)])].into());
    assert!(b.enroll("b".into(), "乙".into(), "m0", &other[&2]));
    let same = suggest(&[(1, vec![sample(5, 8.), sample(6, 18.)])].into());
    assert!(!b.enroll("alias".into(), "另一个甲".into(), "other", &same[&1]));
    assert_eq!(b.identify(&sample(8, 15.)).person, "k");
    let seed = sample(9, 39.);
    assert!(b.finish("m1", "1", &[(seed, None)]));
    for (i, angle) in [(2, 86.), (3, 95.), (4, 90.), (5, 170.)] {
        let m = i.to_string();
        let bad = sample(10 + i, angle);
        assert!(b.finish(&m, &m, &[(bad.clone(), Some("k".into()))]));
        assert!(!b.nominate("k", &m, &bad));
    }
    assert_eq!(b.people["k"].samples.len(), 4);
    assert!(b.people["k"].samples[3].support.is_empty());
    let mut b = bank();
    let weak = sample(11, 70.);
    let actual = b.identify(&weak).score;
    assert!(actual < 90.);
    b.finish(
        "m1",
        "1",
        &[(weak.clone(), Some("k".into())), (sample(12, 35.), None)],
    );
    assert_eq!(b.people["k"].samples[3].sample.id, 12);
    b.finish("m2", "2", &[(weak, Some("k".into()))]);
    assert_eq!(b.people["k"].samples[4].score, actual);
}

#[test]
fn late_nomination_must_improve_the_pool_and_never_replace_a_stable_sample() {
    let mut b = bank();
    b.finish("m1", "1", &[(sample(11, 32.), None)]);
    b.finish("m2", "2", &[(sample(12, 40.), None)]);
    let before = b.people["k"].samples.clone();
    assert!(!b.nominate("k", "m1", &sample(13, 70.)));
    assert!(before == b.people["k"].samples);
    b.finish("m3", "3", &[(sample(13, 48.), None)]);
    assert!(b.people["k"].samples[3].trusted());
    assert!(!b.nominate("k", "m1", &sample(14, 60.)));
    assert_eq!(
        b.people["k"]
            .samples
            .iter()
            .filter(|e| e.meeting == "m1")
            .count(),
        1
    );
    let mut b = bank();
    b.finish("m1", "1", &[(sample(11, 70.), None)]);
    assert!(b.nominate("k", "m1", &sample(14, 35.)));
    assert_eq!(b.people["k"].samples.len(), 4);
    assert_eq!(b.people["k"].samples[3].sample.id, 14);
}

#[test]
fn quality_checks_incomplete_last_frame() {
    let mut pcm: Vec<_> = (0..16000)
        .map(|i| if i % 2 == 0 { 0.2 } else { -0.2 })
        .collect();
    assert!(quality(&pcm).0 > 0.);
    pcm.push(f32::NAN);
    assert_eq!(quality(&pcm), (0., 0.));
}

#[test]
fn low_grade_or_foreign_manual_samples_cannot_outvote_clear_evidence() {
    let mut b = bank();
    let mut weak = sample(4, 40.);
    weak.quality = 0.55;
    weak.seconds = 1.5;
    assert!(b.finish(
        "m1",
        "1",
        &[(weak, Some("k".into())), (sample(5, 35.), None)]
    ));
    assert_eq!(b.people["k"].samples[3].sample.id, 5);
    b.processed.insert("late".into());
    let candidate = sample(8, 70.);
    let measured = b.identify(&candidate).score;
    assert!(b.nominate("k", "late", &candidate));
    assert!(measured < 90.);
    assert_eq!(b.people["k"].samples[4].score, measured);
    let mut b = bank();
    let other = suggest(&[(2, vec![sample(1, 95.), sample(2, 105.)])].into());
    assert!(b.enroll("b".into(), "乙".into(), "m0", &other[&2]));
    let mut prior = b.people["k"].samples[0].clone();
    prior.core = false;
    prior.corrected = true;
    prior.meeting = "old".into();
    prior.sample = sample(5, 86.);
    prior.support.insert("previous".into());
    b.people.get_mut("k").unwrap().samples.push(prior);
    assert!(b.finish("new", "1", &[(sample(6, 38.), None)]));
    assert_eq!(b.people["k"].samples[3].support.len(), 1);
    assert!(!b.people["k"].samples[3].trusted());
}

#[test]
fn short_deliberate_enrollment_is_one_source_and_does_not_change_auto_spacing() {
    let a = sample(1, 0.);
    let mut b = sample(2, 24.);
    b.start = a.end;
    b.end = b.start + 4.;
    let clips = [a.clone(), b.clone()];
    assert!(suggest(&[(1, clips.to_vec())].into()).is_empty());
    let mut bank = Bank::default();
    bank.enroll_selected("one".into(), "甲".into(), "recording", &clips)
        .unwrap();
    assert_eq!(bank.processed.len(), 1);
    assert!(
        bank.people["one"]
            .samples
            .iter()
            .all(|s| s.core && s.support.is_empty())
    );
    assert!(
        bank.enroll_selected("two".into(), "乙".into(), "other", &clips)
            .is_err()
    );
    assert_eq!(bank.people.len(), 1);
    for kind in 0..5 {
        let mut b = b.clone();
        match kind {
            0 => b.start -= 0.1,
            1 => b.vector = a.vector.clone(),
            2 => b.vector = sample(3, 80.).vector,
            3 => b.quality = 0.1,
            _ => b.overlap = true,
        }
        let mut empty = Bank::default();
        assert!(
            empty
                .enroll_selected("x".into(), "乙".into(), "one", &[a.clone(), b])
                .is_err()
        );
        assert!(empty.people.is_empty() && empty.processed.is_empty());
    }
}

#[test]
fn library_prefers_independent_clips_and_checks_nearby_similarity() {
    let first = sample(0, 0.);
    let nearby = |angle| Sample { start: 4., end: 8., ..sample(4, angle) };
    let short = [(1, vec![first.clone(), nearby(25.)])].into();
    assert!(suggest(&short).is_empty());
    assert_eq!(suggest_for_library(&short)[&1].len(), 2);
    let weak = [(1, vec![first.clone(), nearby(56.)])].into();
    assert!(suggest_for_library(&weak).is_empty());
    let long = [(1, vec![first, nearby(25.), sample(2, 15.)])].into();
    let preferred = suggest_for_library(&long);
    assert_eq!(preferred[&1].len(), 2);
    assert!(preferred[&1][0].clip.independent(&preferred[&1][1].clip));
}
