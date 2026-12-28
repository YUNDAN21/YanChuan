mod e1_support;
mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use e1_support::*;
use lc_service::{ServiceError, ServiceFacade};
use support::Scratch;

#[test]
fn test_manual_mode_does_not_request_new_tail_on_stop() {
    let root = Scratch::new();
    let hook = Arc::new(FakeSummary::default());
    let (service, _) = with_options(
        options(root.path()),
        Arc::default(),
        Arc::new(NoHttp),
        Some(hook.clone()),
        LIMIT,
    );
    service.configure_schedule(5, false).unwrap();
    service.start(request("meeting")).unwrap();
    recording(&service);
    end(&service, false);
    assert_eq!(*hook.calls.lock(), ["retire"]);
    assert_eq!(
        service
            .snapshot()
            .unwrap()
            .meeting
            .unwrap()
            .metadata
            .summary_cursor,
        0
    );
}

#[test]
fn idle_worker_is_closed_without_drain_and_automatic_worker_is_drained() {
    for automatic in [true, false] {
        let root = Scratch::new();
        let hook = Arc::new(FakeSummary::default());
        let (service, _) = with_options(
            options(root.path()),
            Arc::default(),
            Arc::new(NoHttp),
            Some(hook.clone()),
            LIMIT,
        );
        service.configure_schedule(5, automatic).unwrap();
        service.start(request("meeting")).unwrap();
        recording(&service);
        if !automatic {
            assert_eq!(*hook.calls.lock(), ["retire"]);
            hook.worker.store(true, SeqCst);
        }
        assert!(!service.snapshot().unwrap().summary_busy);
        end(&service, false);
        let expected = if automatic {
            vec!["retire", "ensure:true", "ensure:false", "close:true"]
        } else {
            vec!["retire", "ensure:false", "close:false"]
        };
        assert_eq!(*hook.calls.lock(), expected);
    }
}

#[test]
fn summary_configuration_failure_does_not_block_preparation_or_finish() {
    let root = Scratch::new();
    let hook = Arc::new(FakeSummary::default());
    let (service, events) = with_options(
        options(root.path()),
        Arc::default(),
        Arc::new(NoHttp),
        Some(hook.clone()),
        LIMIT,
    );
    let mut profile = service.configuration().unwrap().api_profiles.remove(0);
    profile.model = Some("test-model".into());
    profile.api_key = Some("fixture-hook-key".into());
    service
        .set_api_profiles(vec![profile.clone()], &profile.id)
        .unwrap();
    *hook.failure.lock() = Some(ServiceError::request_failed("未配置 fixture-hook-key"));
    service.start(request("meeting")).unwrap();
    recording(&service);
    end(&service, false);
    let snapshot = service.snapshot().unwrap();
    assert_eq!(snapshot.state, "ended");
    assert_eq!(snapshot.summary_state, "未配置 [redacted]");
    assert_eq!(snapshot.meeting.unwrap().metadata.summary_cursor, 0);
    let errors = after_join(&events, "summary.error");
    assert_eq!(errors.len(), 2);
    assert!(
        errors
            .iter()
            .all(|event| event.payload == "未配置 [redacted]")
    );
    assert_eq!(
        *hook.calls.lock(),
        ["retire", "ensure:true", "ensure:false"]
    );
}
