mod e1_support;
mod support;

use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use crossbeam_channel::bounded;
use e1_support::*;
use lc_service::ServiceFacade;
use support::Scratch;

#[test]
fn test_stop_after_session_ends_never_reports_draining() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (gate, control) = Gate::setup();
    *runtime.stop_gate.lock() = Some(gate);
    let (gate, status) = Gate::setup();
    *runtime.status_gate.lock() = Some(gate);
    let (service, events) = service(root.path(), runtime);
    service.start(request("captions")).unwrap();
    recording(&service);
    status.entered();
    let stopped = thread::Builder::new()
        .name("e1-stop".into())
        .spawn({
            let service = service.clone();
            move || service.stop(false).unwrap()
        })
        .unwrap();
    control.entered();
    status.release();
    assert!(service.wait(LIMIT));
    assert_eq!(service.snapshot().unwrap().state, "ended");
    let sequence = service.snapshot().unwrap().sequence;
    control.release();
    stopped.join().unwrap();
    assert_eq!(service.snapshot().unwrap().sequence, sequence);
    assert_eq!(
        after_join(&events, "state").last().unwrap().payload["state"],
        "ended"
    );
}

#[test]
fn test_repeated_stop_reports_draining_once() {
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    let (gate, control) = Gate::setup();
    *runtime.prepare_gate.lock() = Some(gate);
    let (service, events) = service(root.path(), runtime);
    service.start(request("captions")).unwrap();
    control.entered();
    service.stop(false).unwrap();
    service.stop(false).unwrap();
    control.release();
    assert!(service.wait(LIMIT));
    assert_eq!(
        after_join(&events, "state")
            .into_iter()
            .filter(|event| event.payload["state"] == "draining")
            .count(),
        1
    );
}

#[test]
fn concurrent_start_stop_switch_and_idle_unload_make_progress() {
    let root = Scratch::new();
    let (service, events) = with_options(
        options(root.path()),
        Arc::default(),
        Arc::new(NoHttp),
        None,
        Duration::from_millis(1),
    );
    service.configure_schedule(5, false).unwrap();
    let (done_tx, done_rx) = bounded(3);
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for action in 0..3 {
        let service = service.clone();
        let barrier = barrier.clone();
        let done_tx = done_tx.clone();
        workers.push(thread::spawn(move || {
            for iteration in 0..24 {
                barrier.wait();
                match action {
                    0 => {
                        if let Err(error) = service.start(request("meeting")) {
                            assert_eq!(error.message, "请先结束当前任务");
                        }
                    }
                    1 => {
                        service.stop(iteration % 3 == 0).unwrap();
                    }
                    _ => {
                        let id = service.snapshot().unwrap().session_id;
                        if let Err(error) = service.set_source(
                            if iteration % 2 == 0 {
                                "microphone"
                            } else {
                                "system"
                            },
                            id.as_deref(),
                        ) {
                            assert!(matches!(
                                error.message.as_str(),
                                "只能在会议录音过程中切换音源"
                                    | "会议已切换，请重新选择音源"
                                    | "当前没有正在采集的音频"
                            ));
                        }
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
            done_tx.send(()).unwrap();
        }));
    }
    for _ in 0..3 {
        done_rx
            .recv_timeout(LIMIT)
            .expect("concurrent service commands completed");
    }
    for worker in workers {
        worker.join().unwrap();
    }
    end(&service, false);
    let events: Vec<_> = events.try_iter().collect();
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].sequence + 1 == pair[1].sequence)
    );
    let mut last_finished = None;
    for event in events {
        if event.name == "finished" {
            last_finished = event.session_id;
        } else if event.name == "state" && event.payload["state"] == "draining" {
            assert_ne!(event.session_id, last_finished);
        }
    }
}
