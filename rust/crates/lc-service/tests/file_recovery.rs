mod e1_support;
mod support;

use e1_support::*;
use lc_asr_core::{AsrError, AudioData, EngineStatus, Recognition, RecognitionEngine};
use lc_asr_pipeline::{Recognizer, RecognizerOptions};
use lc_meetings::MeetingStore;
use lc_service::ServiceFacade;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Scratch;

struct Engine {
    calls: AtomicUsize,
    pause: usize,
    gate: Mutex<Option<Gate>>,
    fail: bool,
}

impl RecognitionEngine for Engine {
    fn status(&self) -> EngineStatus {
        EngineStatus::new("offline-test")
    }
    fn load(&self) -> lc_asr_core::Result<()> {
        Ok(())
    }
    fn recognize(
        &self,
        _: &AudioData,
        _: Option<&str>,
        _: &str,
    ) -> lc_asr_core::Result<Recognition> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.pause {
            self.gate.lock().take().unwrap().block();
            if self.fail {
                return Err(AsrError::new("inference_failed", "模拟失败"));
            }
        }
        Ok(Recognition {
            text: format!("第{n}段。"),
            language: "Chinese".into(),
        })
    }
}

// Three one-second windows. A constant sample marker drives the fake engine.
// No input or playback device is opened.
fn wave(silent: bool) -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend(96036u32.to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend([1, 0, 1, 0]);
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(32000u32.to_le_bytes());
    bytes.extend([2, 0, 16, 0]);
    bytes.extend(b"data");
    bytes.extend(96000u32.to_le_bytes());
    bytes.resize(96044, if silent { 0 } else { 8 });
    bytes
}

#[test]
fn file_outcomes_and_committed_positions_survive_restart() {
    for (action, pause, status, seconds, entries) in [
        ("prepare", 0, "stopped", 0, 0),
        ("stop", 2, "stopped", 2, 2),
        ("cancel", 2, "cancelled", 2, 2),
        ("fail", 2, "error", 1, 1),
        ("last", 3, "ended", 3, 3),
        ("complete", 4, "ended", 3, 3),
        ("silent", 4, "ended", 3, 0),
        ("exit", 2, "stopped", 2, 2),
    ] {
        let root = Scratch::new();
        let runtime = Arc::new(FakeRuntime::default());
        let (gate, hold) = Gate::setup();
        let gate = if pause == 0 {
            *runtime.prepare_gate.lock() = Some(gate);
            None
        } else {
            Some(gate)
        };
        *runtime.file_recognizer.lock() = Some(
            Recognizer::new(
                Arc::new(Engine {
                    calls: AtomicUsize::new(0),
                    pause,
                    gate: Mutex::new(gate),
                    fail: action == "fail",
                }),
                None,
                RecognizerOptions {
                    chunk_seconds: 1.0,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let (desktop, events) = service(root.path(), runtime.clone());
        desktop.configure_schedule(5, false).unwrap();
        let start = file_request(root.path());
        std::fs::write(start.file.as_ref().unwrap(), wave(action == "silent")).unwrap();
        let source = start.file.clone();
        let id = desktop.start(start).unwrap().session_id;
        if pause < 4 {
            hold.entered();
            if action == "exit" {
                std::thread::scope(|scope| {
                    let close = scope.spawn(|| desktop.close().unwrap());
                    until(|| desktop.snapshot().unwrap().state == "draining");
                    hold.release();
                    close.join().unwrap();
                });
            } else {
                if action != "fail" {
                    desktop.stop_session(&id, action == "cancel").unwrap();
                }
                hold.release();
            }
        }
        assert!(desktop.wait(LIMIT));
        let terminal = events
            .try_iter()
            .find(|event| event.name == "meeting.status")
            .unwrap();
        assert_eq!(terminal.payload["status"], status, "{action}");
        desktop.close().unwrap();
        drop(desktop);
        let next_runtime = Arc::new(FakeRuntime::default());
        let (reopened, _) = service(root.path(), next_runtime.clone());
        let list = reopened.list_meetings().unwrap();
        assert_eq!(list.len(), 1);
        let item = &list[0];
        assert_eq!(item.status, status);
        let progress = item.file_progress.as_ref().unwrap();
        assert_eq!(progress.processed_ms, seconds * 1000);
        assert_eq!(progress.total_ms, Some(3000));
        let data = reopened.open_meeting(&item.directory).unwrap();
        assert_eq!(data.metadata.file_progress, item.file_progress);
        assert_eq!(data.metadata.status, status);
        assert!(data.metadata.ended_at.is_some());
        assert_eq!(data.entries.len(), entries);
        for (index, entry) in data.entries.iter().enumerate() {
            assert_eq!(entry.source_key, format!("file:{index}"));
            assert_eq!(entry.text, format!("第{}段。", index + 1));
        }
        let exported: serde_json::Value =
            serde_json::from_slice(&std::fs::read(item.directory.join("meeting.json")).unwrap())
                .unwrap();
        assert_eq!(exported["status"], status);
        assert_eq!(exported["file_progress"]["processed_ms"], seconds * 1000);
        println!("action={action} persisted={status} position={seconds}/3s entries={entries}");
        #[cfg(windows)]
        if action == "cancel" || action == "fail" || action == "prepare" || action == "exit" {
            let n = progress.committed_chunks.unwrap();
            assert_eq!(n, seconds);
            let path = source.clone().unwrap();
            let mut resume = request("file");
            resume.resume = Some(lc_service::ResumeFile {
                meeting_id: item.id.clone(),
                committed_chunks: n,
            });
            let moved = root.path().join("moved.wav");
            std::fs::rename(&path, &moved).unwrap();
            resume.file = Some(path.clone());
            assert!(reopened.start(resume.clone()).is_err());
            std::fs::copy(&moved, &path).unwrap();
            assert!(reopened.start(resume.clone()).is_err());
            assert_eq!(reopened.snapshot().unwrap().meeting.unwrap(), data);
            resume.file = Some(moved);
            *next_runtime.file_recognizer.lock() = Some(
                Recognizer::new(
                    Arc::new(Engine {
                        calls: AtomicUsize::new(n as usize),
                        pause: 10,
                        gate: Mutex::new(None),
                        fail: false,
                    }),
                    None,
                    RecognizerOptions {
                        chunk_seconds: 1.,
                        ..Default::default()
                    },
                )
                .unwrap(),
            );
            reopened.start(resume.clone()).unwrap();
            assert!(reopened.start(resume.clone()).is_err());
            assert!(reopened.wait(LIMIT));
            assert!(reopened.start(resume).is_err());
            let completed = reopened.snapshot().unwrap().meeting.unwrap();
            assert_eq!(completed.metadata.status, "ended");
            assert_eq!(completed.metadata.id, item.id);
            assert_eq!(completed.entries[..entries], data.entries);
            assert_eq!(completed.entries.len(), 3);
            for (i, row) in completed.entries.iter().enumerate() {
                assert_eq!(row.source_key, format!("file:{i}"));
                assert_eq!(row.start_seconds, i as f64);
                assert_eq!(row.text, format!("第{}段。", i + 1));
            }
            println!(
                "restart after {action} at {n} -> same meeting complete; missing/copy/duplicate rejected"
            );
        }
        if action == "stop" {
            // Use the same input again, with a fresh service and a new session.
            *next_runtime.file_recognizer.lock() = runtime.file_recognizer.lock().take();
            let mut retry = request("file");
            retry.file = source;
            reopened.start(retry).unwrap();
            assert!(reopened.wait(LIMIT));
            let all = reopened.list_meetings().unwrap();
            assert_eq!(all.len(), 2);
            let new = all.iter().find(|m| m.id != item.id).unwrap();
            assert_eq!(new.status, "ended");
            assert_eq!(new.file_progress.as_ref().unwrap().processed_ms, 3000);
            let imported = reopened.open_meeting(&new.directory).unwrap();
            assert_eq!(imported.entries.len(), 3);
            assert_eq!(imported.entries[0].start_seconds, 0.0);
            let original = reopened.open_meeting(&item.directory).unwrap();
            assert_eq!(original.metadata.status, "stopped");
            assert_eq!(original.metadata.file_progress, item.file_progress);
            assert_eq!(original.entries, data.entries);
            println!("reimport=new meeting from 0s original=stopped 2/3s intact");
        }
        reopened.close().unwrap();
    }
}

#[test]
fn interrupted_silent_tail_and_existing_meetings_are_readable_without_exports() {
    let root = Scratch::new();
    let meetings = root.path().join("data/meetings");
    let old = MeetingStore::create(&meetings, "旧会议").unwrap();
    old.append("live:1", 0.0, 1.0, "旧记录").unwrap();
    old.set_status("ended", true).unwrap();
    old.close().unwrap();
    let partial = MeetingStore::create_file(&meetings, "未收尾").unwrap();
    partial.set_status("recording", false).unwrap();
    partial.set_file_duration(3000).unwrap();
    partial
        .append_file_chunk("file:0", 0.0, 1.0, "第一段", 1000)
        .unwrap();
    partial
        .append_file_chunk("file:1", 1.0, 2.0, "", 2000)
        .unwrap();
    partial.close().unwrap();
    std::fs::remove_file(partial.directory().join("meeting.json")).unwrap();
    let (desktop, _) = service(root.path(), Arc::default());
    assert_eq!(desktop.list_meetings().unwrap().len(), 2);
    let recovered = desktop.open_meeting(partial.directory()).unwrap();
    assert!(recovered.metadata.ended_at.is_none());
    assert_eq!(recovered.metadata.status, "interrupted");
    assert!(
        desktop
            .list_meetings()
            .unwrap()
            .iter()
            .any(|m| m.status == "interrupted")
    );
    assert_eq!(recovered.metadata.file_progress.unwrap().processed_ms, 2000);
    assert_eq!(recovered.entries.len(), 1);
    let legacy = desktop.open_meeting(old.directory()).unwrap();
    assert!(legacy.metadata.file_progress.is_none());
    assert_eq!(legacy.entries[0].text, "旧记录");
    desktop.close().unwrap();
}

#[cfg(windows)]
#[test]
fn restart_flac_and_silence_and_refuse_stale_owners() {
    for case in [
        "flac",
        "mp3",
        "silent",
        "changed",
        "restamped",
        "eof",
        "boundary",
    ] {
        let root = Scratch::new();
        let flac = case == "flac";
        let mp3 = case == "mp3";
        let path = root.path().join(if flac {
            "fixture.flac"
        } else if mp3 {
            "静音 样本.Mp3"
        } else {
            "fixture.wav"
        });
        let bytes = if mp3 {
            // MPEG-1 Layer III, 128 kbps / 44.1 kHz, zero side info and spectral data.
            let mut frame = [0u8; 417];
            frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
            frame.repeat(120)
        } else if flac {
            include_bytes!("../../../testdata/synthetic/tone.flac.fixture").to_vec()
        } else {
            wave(true)
        };
        std::fs::write(&path, &bytes).unwrap();
        let mut start = request("file");
        start.file = Some(path.clone());
        let runtime = Arc::new(FakeRuntime::default());
        let (gate, hold) = Gate::setup();
        *runtime.prepare_gate.lock() = Some(gate);
        let (first, _) = service(root.path(), runtime);
        first.configure_schedule(5, false).unwrap();
        first.start(start.clone()).unwrap();
        hold.entered();
        first.stop(false).unwrap();
        hold.release();
        assert!(first.wait(LIMIT));
        let item = first.list_meetings().unwrap().remove(0);
        first.close().unwrap();
        drop(first);
        let store = MeetingStore::open(&item.directory).unwrap();
        store
            .begin_resume(0, &store.file_cursor(0).unwrap().0)
            .unwrap();
        let pos = if flac {
            let decoder = lc_asr_audio_file::AudioDecoder::default();
            let end = decoder
                .chunks(lc_asr_core::AudioSource::Path(&path), 0.25)
                .next()
                .unwrap()
                .unwrap()
                .end;
            assert_ne!(end, 0.25); // 5,512 frames at 22,050 Hz, not exactly 250 ms.
            end
        } else if case == "boundary" {
            0.9
        } else {
            1.
        };
        store
            .commit_file_window(
                0,
                0.,
                if flac { 0.25 } else { pos },
                if flac { "第1段。" } else { "" },
                pos,
                false,
            )
            .unwrap();
        assert!(
            store
                .commit_file_window(0, 0., pos, "重复", pos, false)
                .is_err()
        );
        if case == "eof" {
            store.commit_file_window(1, 1., 2., "", 2., false).unwrap();
            store.commit_file_window(2, 2., 3., "", 3., true).unwrap();
        }
        store.close().unwrap();
        let next = Arc::new(FakeRuntime::default());
        let (desktop, _) = service(root.path(), next.clone());
        let old = desktop.open_meeting(&item.directory).unwrap();
        let end = case == "eof";
        assert_eq!(
            old.metadata.status,
            if end { "ended" } else { "interrupted" }
        );
        let mut resume = start.clone();
        resume.resume = Some(lc_service::ResumeFile {
            meeting_id: item.id.clone(),
            committed_chunks: if end { 3 } else { 1 },
        });
        if case == "changed" || case == "restamped" {
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            let mut replacement = bytes;
            replacement[500] = 40;
            std::fs::write(&path, replacement).unwrap();
            if case == "restamped" {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(time)
                    .unwrap();
            }
        }
        if end || case == "changed" || case == "restamped" {
            assert!(desktop.start(resume).is_err());
            assert_eq!(desktop.snapshot().unwrap().meeting.unwrap(), old);
            desktop.close().unwrap();
            continue;
        }
        let engine = Arc::new(Engine {
            calls: AtomicUsize::new(if flac { 1 } else { 0 }),
            pause: 99,
            gate: Mutex::new(None),
            fail: false,
        });
        *next.file_recognizer.lock() = Some(
            Recognizer::new(
                engine.clone(),
                None,
                RecognizerOptions {
                    chunk_seconds: if flac { 0.25 } else { 1. },
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let (other, _) = service(root.path(), Arc::default());
        other.open_meeting(&item.directory).unwrap();
        let (gate, hold) = Gate::setup();
        *next.prepare_gate.lock() = Some(gate);
        desktop.start(resume.clone()).unwrap();
        hold.entered();
        assert!(desktop.start(resume.clone()).is_err());
        assert!(other.start(resume).is_err());
        assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
        hold.release();
        assert!(desktop.wait(LIMIT));
        let data = desktop.snapshot().unwrap().meeting.unwrap();
        let cursor = data.metadata.file_progress.as_ref().unwrap();
        if case == "boundary" {
            assert_eq!(data.metadata.status, "error");
            assert_eq!(cursor.processed_ms, 900);
            assert_eq!(data.entries, old.entries);
        } else {
            assert_eq!(data.metadata.status, "ended");
            assert!(cursor.eof);
            assert_eq!(
                cursor.committed_chunks,
                Some(if flac || mp3 { 4 } else { 3 })
            );
            if mp3 {
                assert!((3050..3200).contains(&cursor.processed_ms));
                assert_eq!(cursor.total_ms, Some(cursor.processed_ms));
            } else {
                assert_eq!(cursor.processed_ms, if flac { 1000 } else { 3000 });
            }
            assert_eq!(data.entries.len(), if flac { 4 } else { 0 });
            engine.calls.store(0, Ordering::SeqCst);
            desktop.start(start).unwrap();
            assert!(desktop.wait(LIMIT));
            let full = desktop.snapshot().unwrap().meeting.unwrap();
            assert_eq!(full.entries, data.entries);
            assert_eq!(full.metadata.file_progress, data.metadata.file_progress);
        }
        println!("{case}: {cursor:?}, {} entries", data.entries.len());
        other.close().unwrap();
        desktop.close().unwrap();
    }
}

#[test]
fn damaged_media_never_advances_a_checkpoint() {
    let root = Scratch::new();
    let (desktop, events) = service(root.path(), Arc::default());
    desktop.configure_schedule(5, false).unwrap();
    let mut start = request("file");
    let path = root.path().join("bad.m4a");
    std::fs::write(&path, b"broken").unwrap();
    start.file = Some(path);
    for _ in 0..2 {
        desktop.start(start.clone()).unwrap();
        assert!(desktop.wait(LIMIT));
        let data = desktop.snapshot().unwrap().meeting.unwrap();
        assert!(data.entries.is_empty());
        assert_eq!(data.metadata.status, "error");
        let p = data.metadata.file_progress.unwrap();
        assert_eq!(
            (p.processed_ms, p.total_ms, p.committed_chunks, p.eof),
            (0, None, Some(0), false)
        );
        assert!(
            events
                .try_iter()
                .any(|e| e.name == "progress" && e.payload["stage"] == "file_decode")
        );
        start.resume = Some(lc_service::ResumeFile {
            meeting_id: data.metadata.id,
            committed_chunks: 0,
        });
    }
    assert_eq!(desktop.list_meetings().unwrap().len(), 1);
    desktop.close().unwrap();
}

#[test]
fn correcting_a_committed_row_before_semantic_flush_survives_the_tail() {
    use lc_meetings::store::{EditAction, TextEdit};
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (gate, hold) = Gate::setup();
    *runtime.file_recognizer.lock() = Some(
        Recognizer::new(
            Arc::new(Engine {
                calls: AtomicUsize::new(0),
                pause: 2,
                gate: Mutex::new(Some(gate)),
                fail: false,
            }),
            None,
            RecognizerOptions {
                chunk_seconds: 1.,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let (desktop, _) = service(root.path(), runtime);
    desktop.configure_schedule(5, false).unwrap();
    let start = file_request(root.path());
    std::fs::write(start.file.as_ref().unwrap(), wave(false)).unwrap();
    desktop.start(start).unwrap();
    hold.entered();
    let snap = desktop.snapshot().unwrap();
    let meeting = snap.meeting.unwrap();
    let id = &meeting.metadata.id;
    assert_eq!(snap.pending.unwrap().text, "第1段。");
    desktop
        .edit_text(
            id,
            TextEdit {
                entry_id: meeting.entries[0].id,
                revision: 0,
                action: EditAction::Replace {
                    start_utf16: 1,
                    end_utf16: 2,
                    expected: "1".into(),
                    replacement: "一".into(),
                },
            },
        )
        .unwrap();
    let edited = desktop.snapshot().unwrap();
    assert_eq!(edited.pending.unwrap().text, "第一段。");
    assert_eq!(edited.translation_units[0].text, "第一段。");
    hold.release();
    assert!(desktop.wait(LIMIT));
    let done = desktop.snapshot().unwrap();
    assert!(done.pending.is_none());
    assert_eq!(done.captions.len(), 1);
    assert_eq!(done.captions[0].text, "第一段。第2段。第3段。");
    // A semantic caption can contain multiple punctuation-delimited cues.
    let cues = |view: &lc_service::Snapshot| {
        view.translation_units
            .iter()
            .map(|unit| {
                assert!(!unit.pending);
                unit.text.clone()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(cues(&done), ["第一段。", "第2段。", "第3段。"]);
    assert_eq!(cues(&done).concat(), done.captions[0].text);
    desktop
        .edit_text(
            id,
            TextEdit {
                entry_id: 2,
                revision: 0,
                action: EditAction::Replace {
                    start_utf16: 1,
                    end_utf16: 2,
                    expected: "2".into(),
                    replacement: "二".into(),
                },
            },
        )
        .unwrap();
    let final_view = desktop.snapshot().unwrap();
    assert_eq!(final_view.captions[0].text, "第一段。第二段。第3段。");
    assert_eq!(cues(&final_view), ["第一段。", "第二段。", "第3段。"]);
    assert_eq!(cues(&final_view).concat(), final_view.captions[0].text);
    assert_eq!(
        final_view
            .meeting
            .unwrap()
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<String>(),
        final_view.captions[0].text
    );
    desktop.close().unwrap();
}
