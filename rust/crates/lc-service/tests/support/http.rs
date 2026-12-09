use std::sync::{Arc, Weak};

use lc_meetings::Result;
use lc_meetings::http_transport::{
    HttpCancellation, HttpCancellationScope, HttpClient, HttpExchange, HttpRequest, HttpResponse,
};
use parking_lot::{Condvar, Mutex};

#[derive(Default)]
pub struct Signal {
    pub cancelled: Mutex<bool>,
    pub changed: Condvar,
}

impl HttpCancellation for Signal {
    fn cancel(&self) {
        *self.cancelled.lock() = true;
        self.changed.notify_all();
    }
}

#[derive(Default)]
struct Scope {
    inner: Mutex<ScopeState>,
}

#[derive(Default)]
struct ScopeState {
    cancelled: bool,
    active: Option<Weak<dyn HttpCancellation>>,
}

impl HttpCancellation for Scope {
    fn cancel(&self) {
        let active = {
            let mut state = self.inner.lock();
            state.cancelled = true;
            state.active.take().and_then(|handle| handle.upgrade())
        };
        if let Some(active) = active {
            active.cancel();
        }
    }
}

impl HttpCancellationScope for Scope {
    fn is_cancelled(&self) -> bool {
        self.inner.lock().cancelled
    }

    fn register_exchange(&self, exchange: Weak<dyn HttpCancellation>) {
        {
            let mut state = self.inner.lock();
            if !state.cancelled {
                state.active = Some(exchange);
                return;
            }
        }
        if let Some(active) = exchange.upgrade() {
            active.cancel();
        }
    }
}

type Handler = dyn Fn(HttpRequest, Arc<Signal>) -> Result<HttpResponse> + Send + Sync;

pub struct FakeHttp {
    handler: Arc<Handler>,
}

impl FakeHttp {
    pub fn new(
        handler: impl Fn(HttpRequest, Arc<Signal>) -> Result<HttpResponse> + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }
}

struct Exchange {
    handler: Arc<Handler>,
    request: HttpRequest,
    signal: Arc<Signal>,
}

impl HttpClient for FakeHttp {
    fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope> {
        Arc::new(Scope::default())
    }

    fn prepare(&self, request: HttpRequest) -> Result<Box<dyn HttpExchange>> {
        Ok(Box::new(Exchange {
            handler: Arc::clone(&self.handler),
            request,
            signal: Arc::new(Signal::default()),
        }))
    }
}

impl HttpExchange for Exchange {
    fn cancellation(&self) -> Arc<dyn HttpCancellation> {
        self.signal.clone()
    }

    fn send(self: Box<Self>) -> Result<HttpResponse> {
        (self.handler)(self.request, self.signal)
    }
}
