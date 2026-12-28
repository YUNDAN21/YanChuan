use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use lc_pycompat::round_ndigits;
use serde::{Deserialize, Serialize};

use crate::Serializable;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupState {
    Started,
    Completed,
    Failed,
    Reused,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartupEvent {
    pub stage: String,
    pub state: StartupState,
    #[serde(default)]
    pub seconds: f64,
}

impl Serializable for StartupEvent {}

pub type StartupObserver<'a> = dyn Fn(StartupEvent) + Send + Sync + 'a;

/// Nested phases report inclusive wall time. An observer cannot change the
/// operation's result.
#[derive(Default)]
pub struct StartupTimer<'a> {
    observer: Option<&'a StartupObserver<'a>>,
}

impl<'a> StartupTimer<'a> {
    pub fn new(observer: Option<&'a StartupObserver<'a>>) -> Self {
        Self { observer }
    }

    pub fn emit(&self, stage: &str, state: StartupState, seconds: f64) {
        if let Some(observer) = self.observer {
            let event = StartupEvent {
                stage: stage.into(),
                state,
                seconds: round_ndigits(seconds, 4),
            };
            let _ = catch_unwind(AssertUnwindSafe(|| observer(event)));
        }
    }

    /// Observe a synchronous fallible operation and return its original result.
    pub fn phase<T, E>(
        &self,
        stage: &str,
        operation: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let mut phase = Phase {
            timer: self,
            stage,
            started: Instant::now(),
            state: StartupState::Failed,
        };
        self.emit(stage, StartupState::Started, 0.0);
        let result = operation();
        if result.is_ok() {
            phase.state = StartupState::Completed;
        }
        result
    }
}

struct Phase<'a, 'observer> {
    timer: &'a StartupTimer<'observer>,
    stage: &'a str,
    started: Instant,
    state: StartupState,
}

impl Drop for Phase<'_, '_> {
    fn drop(&mut self) {
        self.timer
            .emit(self.stage, self.state, self.started.elapsed().as_secs_f64());
    }
}
