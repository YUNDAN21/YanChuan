use std::panic::{AssertUnwindSafe, catch_unwind};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) fn diagnostic(level: &str, module: &str, message: std::fmt::Arguments<'_>) {
    use std::io::{self, Write};

    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    let _ = writeln!(
        io::stderr().lock(),
        "{now} {level} livecaptions_service.{module}: {message}"
    );
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceEvent {
    pub sequence: i64,
    pub session_id: Option<String>,
    pub name: String,
    pub payload: Value,
}

/// Observer called while the sequence lock is held. It may only enqueue the event.
pub type EventObserver = dyn Fn(ServiceEvent) + Send + Sync;

/// Increment the snapshot's sequence and publish while the caller holds its state lock.
pub fn publish_locked(
    observer: Option<&EventObserver>,
    sequence: &mut i64,
    session_id: Option<&str>,
    name: &str,
    payload: Value,
) {
    *sequence += 1;
    if let Some(observer) = observer {
        let event = ServiceEvent {
            sequence: *sequence,
            session_id: session_id.map(str::to_owned),
            name: name.into(),
            payload,
        };
        if catch_unwind(AssertUnwindSafe(|| observer(event))).is_err() {
            diagnostic("ERROR", "service", format_args!("Service observer failed"));
        }
    }
}
