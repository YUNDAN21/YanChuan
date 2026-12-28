mod e1_support;
#[path = "../../lc-meetings/tests/fake_agent_fixture.rs"]
mod fake_agent_fixture;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use lc_service::{
    DesktopService, DesktopServiceFactories, MeetingSettings, ServiceError, ServiceFacade,
};
use serde_json::json;

use e1_support::{
    FakeRuntime, FakeSummary, LIMIT, NoHttp, historical_meeting, options, with_options,
};
use support::Scratch;

#[test]
fn requested_summary_blocks_deletion_before_it_is_busy() {
    let root = Scratch::new();
    let summary = Arc::new(FakeSummary::default());
    let directory = historical_meeting(root.path(), "等待总结");
    let (service, _) = with_options(
        options(root.path()),
        Arc::default(),
        Arc::new(NoHttp),
        Some(summary.clone()),
        LIMIT,
    );
    service.open_meeting(&directory).unwrap();
    summary.worker.store(true, SeqCst);
    summary.requested.store(true, SeqCst);
    assert!(!service.snapshot().unwrap().summary_busy);
    assert_eq!(
        service.delete_meeting(&directory).unwrap_err().message,
        "该会议正在总结，请等总结完成后再删除"
    );
    assert!(directory.is_dir());
    summary.requested.store(false, SeqCst);
    assert!(service.delete_meeting(&directory).unwrap().current);
    service.close().unwrap();
}

#[test]
fn summary_factory_validation_is_gated_and_precedes_persistence() {
    let root = Scratch::new();
    let summary = Arc::new(FakeSummary::default());
    let profile = serde_json::from_value(json!({
        "id": "test", "name": "测试 API", "base_url": "http://127.0.0.1:1/v1",
        "api_key": "sk-test-fake-01", "model": "fixture"
    }))
    .unwrap();
    MeetingSettings::default()
        .with_profiles(vec![profile], "test")
        .unwrap()
        .save(&root.path().join("data/meeting-settings.json"))
        .unwrap();
    let validations = Arc::new(AtomicUsize::new(0));
    let calls = validations.clone();
    let service = DesktopService::builder(options(root.path()))
        .runtime(Arc::new(FakeRuntime::default()))
        .http(Arc::new(NoHttp))
        .summary_manager(summary.clone())
        .factories(DesktopServiceFactories {
            summary: Some(Arc::new(move |_| {
                calls.fetch_add(1, SeqCst);
                Err(ServiceError::request_failed("测试总结配置无效"))
            })),
            ..DesktopServiceFactories::default()
        })
        .build()
        .unwrap();

    service.configure_schedule(5, false).unwrap();
    assert_eq!(validations.load(SeqCst), 0);
    assert_eq!(
        service.select_api_profile("test").unwrap_err().message,
        "测试总结配置无效"
    );
    assert_eq!(validations.load(SeqCst), 1);
    summary.worker.store(true, SeqCst);
    assert_eq!(
        service.configure_schedule(10, false).unwrap_err().message,
        "测试总结配置无效"
    );
    assert_eq!(validations.load(SeqCst), 2);
    assert_eq!(service.configuration().unwrap().interval_minutes, Some(5));
    service.close().unwrap();
}
