use std::io::Read;
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::Result;

#[cfg(windows)]
pub use crate::winhttp::WinHttpClient;

pub const USER_AGENT: &str = concat!("YanChuan/", env!("CARGO_PKG_VERSION"));
pub const API_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
pub type Headers = Vec<(String, String)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectPolicy {
    Never,
    NoHttpsDowngrade,
}

/// Headers may contain authorization material and are deliberately excluded from diagnostics.
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Vec<u8>,
    /// Upper bound for establishing a connection.
    pub connect_timeout: Duration,
    /// Upper bound for one blocking send or receive operation.
    pub io_timeout: Duration,
    /// Bound from send through the final body read. Asset downloads use None.
    pub total_timeout: Option<Duration>,
    pub redirects: RedirectPolicy,
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: Headers,
    /// Read failures use ConnectionAborted for cancellation, TimedOut for deadlines,
    /// and Other for remaining transport failures.
    pub body: Box<dyn Read + Send>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub trait HttpCancellation: Send + Sync {
    /// Idempotent. May run before send, during connection/header wait, or while reading.
    fn cancel(&self);
}

/// A sticky cancellation scope for one operation with serial HTTP exchanges.
pub trait HttpCancellationScope: HttpCancellation {
    fn is_cancelled(&self) -> bool;

    /// Replace the active exchange. If already cancelled, cancel this exchange
    /// before returning. The caller retains a strong handle through the body read.
    fn register_exchange(&self, exchange: Weak<dyn HttpCancellation>);
}

pub trait HttpExchange: Send {
    fn cancellation(&self) -> Arc<dyn HttpCancellation>;

    /// All HTTP statuses return a response. Transport errors use cancelled,
    /// http_timeout, or http_connection_failed.
    fn send(self: Box<Self>) -> Result<HttpResponse>;
}

pub trait HttpClient: Send + Sync {
    /// Create an independent cancellation scope before starting an operation.
    fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope>;

    /// Prepare a cancellable exchange without issuing network I/O.
    fn prepare(&self, request: HttpRequest) -> Result<Box<dyn HttpExchange>>;
}
