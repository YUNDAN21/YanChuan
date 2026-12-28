#![cfg(windows)]

use std::fs;
use std::path::PathBuf;

use lc_backend::Router;
use lc_meetings::MeetingStore;
use lc_service::{DesktopService, DesktopServiceOptions, ServiceFacade};
use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn test_context_reset_requires_matching_meeting_and_retrieval_usage() {
    let root = Scratch(std::env::temp_dir().join(format!("lc-h1-context-{}", std::process::id())));
    fs::create_dir(&root.0).unwrap();
    let desktop = DesktopService::new(
        DesktopServiceOptions {
            root: root.0.clone(),
            native_library: None,
            ort_library: root.0.join("unused-ort.dll"),
            device: None,
            capture: None,
        },
        None,
    )
    .unwrap();
    let store = MeetingStore::create(&root.0.join("data/meetings"), "上下文").unwrap();
    let meeting = desktop.open_meeting(store.directory()).unwrap();
    store.close().unwrap();

    let router = Router::new(&desktop);
    let call = |method: &str, params: Value| router.dispatch(method, params.as_object().unwrap());
    assert_eq!(
        call("chat.context.reset", json!({"meeting_id":"other"}))
            .unwrap_err()
            .message,
        "当前会议已切换，请重新打开上下文设置"
    );
    let configuration = call("configuration.get", json!({})).unwrap();
    let context = call(
        "chat.context.reset",
        json!({"meeting_id":meeting.metadata.id}),
    )
    .unwrap();
    assert_eq!(
        context
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "summary",
            "through_message",
            "model",
            "updated_at",
            "status",
            "request_id",
            "error",
            "revision"
        ]
    );
    let usage = call("chat.usage", json!({})).unwrap();
    assert_eq!(usage["meeting_id"], meeting.metadata.id);
    assert_eq!(usage["compressed"], false);
    assert_eq!(usage["can_compress"], false);
    assert_eq!(usage["retrieval_mode"], false);
    assert_eq!(usage["tool_tokens"], 0);
    assert_eq!(call("configuration.get", json!({})).unwrap(), configuration);
    desktop.close().unwrap();
}
