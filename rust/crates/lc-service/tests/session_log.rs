mod e1_support;
mod support;

use std::fs;
use std::process::Command;
use std::sync::Arc;

use e1_support::*;
use lc_asr_core::AsrError;
use lc_service::ServiceFacade;
use lc_service::runtime::cpu_threads;
use serde_json::Value;
use support::Scratch;

const CHILD: &str = "LC_E1_SESSION_LOG_CASE";

fn session_diagnostics(fail: bool) -> Option<String> {
    if std::env::var_os(CHILD).is_none() {
        let test = if fail {
            "test_session_failure_is_logged_with_code_and_redacted_message"
        } else {
            "test_session_start_and_end_are_logged_without_transcript"
        };
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "diagnostic test child failed");
        return Some(String::from_utf8(output.stderr).unwrap());
    }
    let root = Scratch::new();
    let runtime = Arc::new(FakeRuntime::default());
    if fail {
        *runtime.failure.lock() = Some(AsrError::new(
            "capture_failed",
            "音频采集失败 key=fixture-session-secret",
        ));
    }
    let (service, events) = service(root.path(), runtime);
    service.configure_schedule(5, false).unwrap();
    let mut profile = service.configuration().unwrap().api_profiles.remove(0);
    profile.model = Some("fixture".into());
    profile.api_key = Some("fixture-session-secret".into());
    service
        .set_api_profiles(vec![profile.clone()], &profile.id)
        .unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    end(&service, false);
    if fail {
        let events: Vec<_> = events
            .try_iter()
            .filter(|event| event.name != "configuration")
            .collect();
        assert!(
            events
                .iter()
                .all(|event| !event.payload.to_string().contains("fixture-session-secret"))
        );
        assert!(
            events
                .iter()
                .any(|event| event.payload == "音频采集失败 key=[redacted]")
        );
    }
    None
}

#[test]
fn test_session_start_and_end_are_logged_without_transcript() {
    if let Some(log) = session_diagnostics(false) {
        assert!(log.contains("session started mode=meeting source=system language=auto"));
        assert!(log.contains("session ended mode=meeting result=completed"));
        assert!(log.contains("entries=1"));
        assert!(!log.contains(TRANSCRIPT));
    }
}

#[test]
fn test_session_failure_is_logged_with_code_and_redacted_message() {
    if let Some(log) = session_diagnostics(true) {
        assert!(log.contains("session failed mode=meeting code=capture_failed type=ASRError"));
        assert!(log.contains("session ended mode=meeting result=error"));
        assert!(log.contains("[redacted]"));
        assert!(!log.contains("fixture-session-secret"));
    }
}

#[test]
fn test_cpu_threads_use_half_the_processors_between_four_and_eight() {
    for (logical, threads) in [(4, 4), (8, 4), (12, 6), (16, 8), (64, 8)] {
        assert_eq!(cpu_threads(Some(logical)), threads);
    }
    assert!((4..=8).contains(&cpu_threads(None)));
    assert_eq!(lc_service::runtime::GPU_THREADS, 4);
}

#[test]
fn session_startup_log_appends_attempts_and_finishes_before_recording() {
    let root = Scratch::new();
    let (service, events) = service(root.path(), Arc::default());
    for _ in 0..2 {
        service.start(request("captions")).unwrap();
        recording(&service);
        end(&service, false);
    }
    let contents = fs::read_to_string(root.path().join("data/desktop/startup.jsonl")).unwrap();
    let trace: Vec<Value> = contents
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let totals: Vec<_> = trace
        .iter()
        .filter(|row| row["stage"] == "startup_total")
        .collect();
    assert_eq!(totals.len(), 4);
    assert_eq!(totals[0]["attempt"], totals[1]["attempt"]);
    assert_ne!(totals[1]["attempt"], totals[2]["attempt"]);
    assert_eq!(totals[2]["attempt"], totals[3]["attempt"]);
    assert_eq!(totals[0]["state"], "started");
    assert_eq!(totals[1]["state"], "completed");
    assert!(totals[0]["seconds"].as_number().unwrap().is_f64());
    let events: Vec<_> = events.try_iter().collect();
    for (index, event) in events.iter().enumerate() {
        if event.name == "state" && event.payload["state"] == "recording" {
            let ready = &events[index - 1];
            assert_eq!(ready.name, "progress");
            assert_eq!(ready.payload["stage"], "startup_total");
            assert_eq!(ready.payload["state"], "completed");
        }
    }
}
