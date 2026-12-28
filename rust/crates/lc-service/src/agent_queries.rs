use std::collections::BTreeMap;
use std::sync::Arc;

use lc_meetings::agent_catalog::{AgentCatalog, local_agent_catalog};
use lc_meetings::agent_process::{AgentCancellationScope, AgentProcessSpawner};
use lc_meetings::local_agent::{LocalAgentSettings, local_agent_version};
use parking_lot::Mutex;

use crate::{Result, ServiceError};

#[derive(Default)]
pub struct ApiQueryCancellations {
    state: Mutex<Queries>,
}

#[derive(Default)]
struct Queries {
    closed: bool,
    next: u64,
    active: BTreeMap<u64, Box<dyn FnOnce() + Send>>,
}

impl ApiQueryCancellations {
    pub fn is_closed(&self) -> bool {
        self.state.lock().closed
    }

    /// Register before opening any HTTP exchange or spawning an agent process.
    pub fn register(&self, cancel: impl FnOnce() + Send + 'static) -> Option<ApiQuery<'_>> {
        let mut state = self.state.lock();
        if state.closed {
            return None;
        }
        state.next += 1;
        let id = state.next;
        state.active.insert(id, Box::new(cancel));
        Some(ApiQuery {
            registry: self,
            id: Some(id),
        })
    }

    /// Close admission first and invoke each cancellation with the registry lock released.
    pub fn cancel_all(&self) {
        let active = {
            let mut state = self.state.lock();
            state.closed = true;
            std::mem::take(&mut state.active)
        };
        for cancel in active.into_values() {
            cancel();
        }
    }
}

pub struct ApiQuery<'a> {
    registry: &'a ApiQueryCancellations,
    id: Option<u64>,
}

impl ApiQuery<'_> {
    /// Atomically finish the request and report whether shutdown already claimed it.
    pub fn finish(mut self) -> bool {
        self.remove()
    }

    fn remove(&mut self) -> bool {
        let Some(id) = self.id.take() else {
            return false;
        };
        let (callback, closed) = {
            let mut state = self.registry.state.lock();
            (state.active.remove(&id), state.closed)
        };
        drop(callback);
        !closed
    }
}

impl Drop for ApiQuery<'_> {
    fn drop(&mut self) {
        self.remove();
    }
}

pub fn agent_version(
    settings: &LocalAgentSettings,
    spawner: Arc<dyn AgentProcessSpawner>,
    cancellations: &ApiQueryCancellations,
) -> Result<String> {
    query(spawner.as_ref(), cancellations, |spawner, scope| {
        local_agent_version(settings, spawner, scope)
    })
}

pub fn agent_catalog(
    settings: &LocalAgentSettings,
    include_models: bool,
    spawner: Arc<dyn AgentProcessSpawner>,
    cancellations: &ApiQueryCancellations,
) -> Result<AgentCatalog> {
    query(spawner.as_ref(), cancellations, |spawner, scope| {
        local_agent_catalog(settings, include_models, spawner, scope)
    })
}

fn query<T>(
    spawner: &dyn AgentProcessSpawner,
    cancellations: &ApiQueryCancellations,
    run: impl FnOnce(
        &dyn AgentProcessSpawner,
        Arc<dyn AgentCancellationScope>,
    ) -> lc_meetings::Result<T>,
) -> Result<T> {
    let cancelled = || ServiceError::new("cancelled", "已取消本地 Agent 查询。");
    let scope = spawner.cancellation_scope();
    let ticket = register_agent_query(cancellations, scope.clone()).ok_or_else(cancelled)?;
    let result = run(spawner, scope);
    if ticket.finish() {
        Ok(result?)
    } else {
        Err(cancelled())
    }
}

pub fn register_agent_query(
    cancellations: &ApiQueryCancellations,
    scope: Arc<dyn AgentCancellationScope>,
) -> Option<ApiQuery<'_>> {
    cancellations.register(move || scope.cancel())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;

    struct FakeAgentScope(AtomicUsize);

    impl AgentCancellationScope for FakeAgentScope {
        fn cancel(&self) {
            self.0.fetch_add(1, SeqCst);
        }

        fn is_cancelled(&self) -> bool {
            self.0.load(SeqCst) != 0
        }

        fn attach(&self, _abort: Arc<dyn Fn() + Send + Sync>) -> lc_meetings::Result<()> {
            unreachable!("this test registers an existing cancellation scope")
        }

        fn detach(&self) {}
    }

    #[test]
    fn shutdown_cancels_agent_and_http_once_and_closes_admission() {
        let queries = Arc::new(ApiQueryCancellations::default());
        let agent = Arc::new(FakeAgentScope(AtomicUsize::new(0)));
        let agent_ticket = register_agent_query(&queries, agent.clone()).unwrap();
        let http_count = Arc::new(AtomicUsize::new(0));
        let count = http_count.clone();
        let registry = queries.clone();
        let http_ticket = queries
            .register(move || {
                assert!(registry.is_closed());
                count.fetch_add(1, SeqCst);
            })
            .unwrap();
        let finished = queries
            .register(|| panic!("finished query was cancelled"))
            .unwrap();
        assert!(finished.finish());
        drop(
            queries
                .register(|| panic!("dropped query was cancelled"))
                .unwrap(),
        );

        queries.cancel_all();
        queries.cancel_all();
        assert_eq!(agent.0.load(SeqCst), 1);
        assert_eq!(http_count.load(SeqCst), 1);
        assert!(!agent_ticket.finish());
        assert!(!http_ticket.finish());
        assert!(register_agent_query(&queries, agent).is_none());
    }
}
