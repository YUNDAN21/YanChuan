use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_IO_PENDING, GetLastError};
use windows_sys::Win32::Networking::WinHttp::*;

use crate::http_transport::{
    Headers, HttpCancellation, HttpCancellationScope, HttpClient, HttpExchange, HttpRequest,
    HttpResponse, RedirectPolicy, USER_AGENT,
};
use crate::protocols::{HttpUrl, normalize_url};
use crate::{MeetingError, Result};

/// Uses Windows proxy settings, certificate validation and asynchronous request handles.
#[derive(Default)]
pub struct WinHttpClient;

impl HttpClient for WinHttpClient {
    fn cancellation_scope(&self) -> Arc<dyn HttpCancellationScope> {
        Arc::new(CancellationScope::default())
    }

    fn prepare(&self, request: HttpRequest) -> Result<Box<dyn HttpExchange>> {
        let normalized = normalize_url(&request.url);
        let url = HttpUrl::parse(&normalized, true).map_err(|_| Failure::Connection.error())?;
        if url.port == Some(0) {
            return Err(Failure::Connection.error());
        }
        let mut target = if url.path.is_empty() {
            "/".to_owned()
        } else {
            url.path.to_owned()
        };
        if !url.query.is_empty() {
            target.push('?');
            target.push_str(url.query);
        }
        let mut headers = String::new();
        for (name, value) in &request.headers {
            if name.eq_ignore_ascii_case("User-Agent") {
                continue;
            }
            if name.is_empty()
                || name.contains(['\0', '\r', '\n', ':'])
                || value.contains(['\0', '\r', '\n'])
            {
                return Err(Failure::Connection.error());
            }
            headers.push_str(name);
            headers.push_str(": ");
            headers.push_str(value);
            headers.push_str("\r\n");
        }
        let length = u32::try_from(request.body.len()).map_err(|_| Failure::Connection.error())?;
        Ok(Box::new(Exchange {
            host: wide(url.host)?,
            port: url.port.unwrap_or(if url.secure { 443 } else { 80 }),
            secure: url.secure,
            target: wide(&target)?,
            method: wide(&request.method)?,
            headers: wide(&headers)?,
            length,
            connect_timeout: request.connect_timeout,
            io_timeout: request.io_timeout,
            total_timeout: request.total_timeout,
            redirects: request.redirects,
            control: Arc::new(Control::new(request.body)),
        }))
    }
}

fn wide(text: &str) -> Result<Vec<u16>> {
    if text.contains('\0') {
        return Err(Failure::Connection.error());
    }
    Ok(text.encode_utf16().chain([0]).collect())
}

#[derive(Default)]
struct CancellationScope {
    inner: Mutex<ScopeState>,
}

#[derive(Default)]
struct ScopeState {
    cancelled: bool,
    exchange: Option<Weak<dyn HttpCancellation>>,
}

impl HttpCancellation for CancellationScope {
    fn cancel(&self) {
        let exchange = {
            let mut inner = self.inner.lock();
            inner.cancelled = true;
            inner
                .exchange
                .take()
                .and_then(|exchange| exchange.upgrade())
        };
        if let Some(exchange) = exchange {
            exchange.cancel();
        }
    }
}

impl HttpCancellationScope for CancellationScope {
    fn is_cancelled(&self) -> bool {
        self.inner.lock().cancelled
    }

    fn register_exchange(&self, exchange: Weak<dyn HttpCancellation>) {
        {
            let mut inner = self.inner.lock();
            if !inner.cancelled {
                inner.exchange = Some(exchange);
                return;
            }
        }
        if let Some(exchange) = exchange.upgrade() {
            exchange.cancel();
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Failure {
    Cancelled,
    Timeout,
    Connection,
}

impl Failure {
    fn from_winhttp(code: u32) -> Self {
        match code {
            ERROR_WINHTTP_TIMEOUT => Self::Timeout,
            ERROR_WINHTTP_OPERATION_CANCELLED => Self::Cancelled,
            _ => Self::Connection,
        }
    }

    fn error(self) -> MeetingError {
        let (code, message) = match self {
            Self::Cancelled => ("cancelled", "已取消 HTTP 请求。"),
            Self::Timeout => ("http_timeout", "HTTP 请求超时。"),
            Self::Connection => ("http_connection_failed", "HTTP 连接或传输失败。"),
        };
        MeetingError::new(code, message)
    }

    fn io_error(self) -> io::Error {
        let kind = match self {
            Self::Cancelled => io::ErrorKind::ConnectionAborted,
            Self::Timeout => io::ErrorKind::TimedOut,
            Self::Connection => io::ErrorKind::Other,
        };
        io::Error::new(kind, self.error())
    }
}

// Store the opaque token as an integer. Only the gate may operate on a request handle.
struct Handle(usize);

impl Handle {
    fn new(raw: *mut c_void) -> std::result::Result<Self, Failure> {
        if raw.is_null() {
            return Err(last_failure());
        }
        Ok(Self(raw as usize))
    }

    fn raw(&self) -> *mut c_void {
        self.0 as *mut c_void
    }

    fn set_dword_option(&self, option: u32, value: u32) -> NativeResult<()> {
        // SAFETY: This handle is live, and the caller selected an option that expects a DWORD.
        if unsafe {
            WinHttpSetOption(
                self.raw(),
                option,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            )
        } == 0
        {
            return Err(last_failure());
        }
        Ok(())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: This instance uniquely owns the live WinHTTP handle.
        unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

fn last_failure() -> Failure {
    // SAFETY: GetLastError reads the calling thread's error immediately after a failed API call.
    Failure::from_winhttp(unsafe { GetLastError() })
}

type NativeResult<T> = std::result::Result<T, Failure>;

struct Control {
    gate: Mutex<Gate>,
    signals: Arc<Signals>,
}

#[derive(Default)]
struct Gate {
    handle: Option<Handle>,
    failure: Option<Failure>,
}

struct Signals {
    request_body: Vec<u8>,
    state: Mutex<SignalState>,
    changed: Condvar,
}

#[derive(Default)]
struct SignalState {
    completion: Option<NativeResult<u32>>,
    stopped: Option<Failure>,
    read_buffer: Vec<u8>,
    closed: bool,
    cleanup: Option<Sender<CleanupMessage>>,
}

impl Signals {
    fn handle_closed(&self) {
        let cleanup = {
            let mut state = self.state.lock();
            state.closed = true;
            state.cleanup.take()
        };
        if let Some(cleanup) = cleanup {
            let _ = cleanup.send(CleanupMessage::Closed);
        }
    }
}

impl Control {
    fn new(request_body: Vec<u8>) -> Self {
        Self {
            gate: Mutex::new(Gate::default()),
            signals: Arc::new(Signals {
                request_body,
                state: Mutex::new(SignalState::default()),
                changed: Condvar::new(),
            }),
        }
    }

    fn bind(&self, handle: Handle) -> NativeResult<()> {
        let mut gate = self.gate.lock();
        if let Some(failure) = gate.failure {
            return Err(failure);
        }
        gate.handle = Some(handle);
        Ok(())
    }

    fn with_handle<T>(
        &self,
        operation: impl FnOnce(*mut c_void) -> NativeResult<T>,
    ) -> NativeResult<T> {
        let gate = self.gate.lock();
        if let Some(failure) = gate.failure {
            return Err(failure);
        }
        operation(gate.handle.as_ref().ok_or(Failure::Connection)?.raw())
    }

    fn stop(&self, failure: Failure) {
        let mut gate = self.gate.lock();
        if gate.failure.is_some() {
            return;
        }
        gate.failure = Some(failure);
        self.signals.state.lock().stopped = Some(failure);
        self.signals.changed.notify_all();
        // Keep the gate until the request has been closed, ahead of its parents.
        drop(gate.handle.take());
    }

    fn check(&self, deadline: Option<Instant>) -> NativeResult<()> {
        if let Some(failure) = self.gate.lock().failure {
            return Err(failure);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            self.stop(Failure::Timeout);
            return Err(self.gate.lock().failure.unwrap_or(Failure::Timeout));
        }
        Ok(())
    }

    fn run(
        &self,
        total_deadline: Option<Instant>,
        io_timeout: Duration,
        operation: impl FnOnce(*mut c_void) -> i32,
    ) -> NativeResult<u32> {
        self.check(total_deadline)?;
        let phase_deadline = Instant::now().checked_add(io_timeout);
        let deadline = match (phase_deadline, total_deadline) {
            (Some(phase), Some(total)) => Some(phase.min(total)),
            (phase, total) => phase.or(total),
        };
        self.with_handle(|handle| {
            // An asynchronous function may deliver its completion before returning.
            if operation(handle) == 0 {
                // SAFETY: This is the failing async call's thread-local error code.
                let code = unsafe { GetLastError() };
                if code != ERROR_IO_PENDING {
                    return Err(Failure::from_winhttp(code));
                }
            }
            Ok(())
        })?;
        let mut state = self.signals.state.lock();
        loop {
            if let Some(failure) = state.stopped {
                return Err(failure);
            }
            if let Some(deadline) = deadline
                && Instant::now() >= deadline
            {
                drop(state);
                self.stop(Failure::Timeout);
                return Err(self.gate.lock().failure.unwrap_or(Failure::Timeout));
            }
            if let Some(completion) = state.completion.take() {
                return completion;
            }
            if let Some(deadline) = deadline {
                self.signals.changed.wait_until(&mut state, deadline);
            } else {
                self.signals.changed.wait(&mut state);
            }
        }
    }
}

impl HttpCancellation for Control {
    fn cancel(&self) {
        self.stop(Failure::Cancelled);
    }
}

unsafe extern "system" fn status_callback(
    _handle: *mut c_void,
    raw_context: usize,
    status: u32,
    info: *mut c_void,
    length: u32,
) {
    if raw_context == 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let raw = raw_context as *const Signals;
        if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
            // SAFETY: Installation transferred one Arc to WinHTTP. HANDLE_CLOSING is
            // the handle's final callback and releases that reference exactly once.
            let signals = unsafe { Arc::from_raw(raw) };
            signals.handle_closed();
            return;
        }
        let completion = match status {
            WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
            | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Ok(0),
            WINHTTP_CALLBACK_STATUS_READ_COMPLETE => Ok(length),
            WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
                // SAFETY: WinHTTP supplies a WINHTTP_ASYNC_RESULT for this notification.
                let error = unsafe { (*info.cast::<WINHTTP_ASYNC_RESULT>()).dwError };
                Err(Failure::from_winhttp(error))
            }
            _ => return,
        };
        // SAFETY: The Arc assigned to this handle remains alive until its final callback.
        let signals = unsafe { &*raw };
        signals.state.lock().completion = Some(completion);
        signals.changed.notify_all();
    }));
}

struct Exchange {
    host: Vec<u16>,
    port: u16,
    secure: bool,
    target: Vec<u16>,
    method: Vec<u16>,
    headers: Vec<u16>,
    length: u32,
    connect_timeout: Duration,
    io_timeout: Duration,
    total_timeout: Option<Duration>,
    redirects: RedirectPolicy,
    control: Arc<Control>,
}

impl HttpExchange for Exchange {
    fn cancellation(&self) -> Arc<dyn HttpCancellation> {
        self.control.clone()
    }

    fn send(self: Box<Self>) -> Result<HttpResponse> {
        self.send_request().map_err(Failure::error)
    }
}

const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

struct PendingClose {
    _connection: Handle,
    signals: Arc<Signals>,
    deadline: Instant,
}

impl PendingClose {
    fn ready_to_release(&self, now: Instant) -> bool {
        let mut state = self.signals.state.lock();
        if state.closed {
            return true;
        }
        if now < self.deadline {
            return false;
        }
        state.cleanup = None;
        drop(state);
        cleanup_diagnostic("WinHTTP request HANDLE_CLOSING notification timed out");
        true
    }
}

enum CleanupMessage {
    Pending(PendingClose),
    Closed,
}

fn cleanup_diagnostic(message: &str) {
    let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    let _ = writeln!(
        io::stderr().lock(),
        "{timestamp} WARNING livecaptions_meetings.winhttp: {message}"
    );
}

fn reap_connections(receiver: Receiver<CleanupMessage>) {
    let mut pending: Vec<PendingClose> = Vec::new();
    loop {
        for message in receiver.try_iter() {
            if let CleanupMessage::Pending(connection) = message {
                pending.push(connection);
            }
        }
        let now = Instant::now();
        pending.retain(|connection| !connection.ready_to_release(now));

        // A new connection or a closing callback can make work ready before
        // the earliest deadline. Both wake this same receiver.
        let message = match pending.iter().map(|connection| connection.deadline).min() {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match receiver.recv_timeout(remaining) {
                    Err(RecvTimeoutError::Timeout) => continue,
                    result => result.ok(),
                }
            }
            None => receiver.recv().ok(),
        };
        match message {
            Some(CleanupMessage::Pending(connection)) => pending.push(connection),
            Some(CleanupMessage::Closed) => {}
            None => return,
        }
    }
}

fn cleanup_sender() -> NativeResult<Sender<CleanupMessage>> {
    static CLEANUP: Mutex<Option<Sender<CleanupMessage>>> = Mutex::new(None);
    let mut cleanup = CLEANUP.lock();
    if let Some(sender) = cleanup.as_ref() {
        return Ok(sender.clone());
    }
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("winhttp-cleanup".into())
        .spawn(move || {
            let _ = catch_unwind(AssertUnwindSafe(|| reap_connections(receiver)));
        })
        .map_err(|_| Failure::Connection)?;
    *cleanup = Some(sender.clone());
    Ok(sender)
}

struct RunningRequest {
    control: Arc<Control>,
    connection: Option<Handle>,
    cleanup: Sender<CleanupMessage>,
    total_deadline: Option<Instant>,
    io_timeout: Duration,
    eof: bool,
}

impl Drop for RunningRequest {
    fn drop(&mut self) {
        // Cancellation may already have closed the request. The gate ensures the
        // close call has returned before the connection handle can be released.
        drop(self.control.gate.lock().handle.take());
        let connection = self.connection.take().expect("request owns its connection");
        let mut state = self.control.signals.state.lock();
        if state.closed {
            drop(state);
            drop(connection);
            return;
        }
        state.cleanup = Some(self.cleanup.clone());
        drop(state);
        // Waiting for the native callback must not extend the caller's deadline.
        let pending = PendingClose {
            _connection: connection,
            signals: self.control.signals.clone(),
            deadline: Instant::now() + CLOSE_TIMEOUT,
        };
        if self.cleanup.send(CleanupMessage::Pending(pending)).is_err() {
            cleanup_diagnostic("WinHTTP cleanup worker is unavailable");
        }
    }
}

impl Exchange {
    fn send_timeout(&self) -> Duration {
        // WinHttpSendRequest covers connection setup as well as writing data.
        self.connect_timeout.saturating_add(self.io_timeout)
    }

    fn send_request(self) -> NativeResult<HttpResponse> {
        let send_timeout = self.send_timeout();
        let total_deadline = self
            .total_timeout
            .and_then(|timeout| Instant::now().checked_add(timeout));
        self.control.check(total_deadline)?;
        let cleanup = cleanup_sender()?;
        let connection = connect(&self.host, self.port)?;
        let request = self.open_request(&connection)?;
        let context = install_callback(&request, &self.control.signals)?;
        let running = RunningRequest {
            control: self.control,
            connection: Some(connection),
            cleanup,
            total_deadline,
            io_timeout: self.io_timeout,
            eof: false,
        };
        running.control.bind(request)?;

        let optional = if self.length == 0 {
            null()
        } else {
            running.control.signals.request_body.as_ptr().cast()
        };
        running
            .control
            .run(total_deadline, send_timeout, |handle| {
                // SAFETY: The gate keeps the request live during the initiating API call.
                // WinHTTP copies the headers and holds the optional body through redirects
                // and authentication; the callback context retains that buffer until closure.
                unsafe {
                    WinHttpSendRequest(
                        handle,
                        self.headers.as_ptr(),
                        u32::MAX,
                        optional,
                        self.length,
                        self.length,
                        context,
                    )
                }
            })?;
        running
            .control
            .run(total_deadline, self.io_timeout, |handle| {
                // SAFETY: The request is live and SENDREQUEST_COMPLETE has been received.
                unsafe { WinHttpReceiveResponse(handle, null_mut()) }
            })?;
        let (status, headers) = running.control.with_handle(response_headers)?;
        running.control.check(total_deadline)?;
        let body: Box<dyn Read + Send> = if (200..300).contains(&status) {
            running
                .control
                .signals
                .state
                .lock()
                .read_buffer
                .resize(64 * 1024, 0);
            Box::new(running)
        } else {
            // Error diagnostics depend on the status and headers only.
            Box::new(io::empty())
        };
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn open_request(&self, connection: &Handle) -> NativeResult<Handle> {
        let flags = if self.secure { WINHTTP_FLAG_SECURE } else { 0 };
        // SAFETY: connection remains live, and the method and object name are NUL-terminated.
        let request = Handle::new(unsafe {
            WinHttpOpenRequest(
                connection.raw(),
                self.method.as_ptr(),
                self.target.as_ptr(),
                null(),
                null(),
                null(),
                flags,
            )
        })?;
        let connect_ms = millis(self.connect_timeout);
        let io_ms = millis(self.io_timeout);
        // SAFETY: The request is live. Configure its own timeouts before initiating I/O.
        if unsafe { WinHttpSetTimeouts(request.raw(), connect_ms, connect_ms, io_ms, io_ms) } == 0 {
            return Err(last_failure());
        }
        // Python's opener does not retain cookies between requests. Keep shared
        // session state from adding cookies to another request.
        request.set_dword_option(WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES)?;
        // Match urllib: never use the user's Windows credentials for the server or proxy.
        request.set_dword_option(
            WINHTTP_OPTION_AUTOLOGON_POLICY,
            WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
        )?;
        set_redirect_policy(&request, self.redirects)?;
        Ok(request)
    }
}

fn connect(host: &[u16], port: u16) -> NativeResult<Handle> {
    // Retain a single session for the process lifetime. Closing and reopening
    // sessions during cancellation leaves native WinHTTP resources behind.
    static SESSION: Mutex<Option<Handle>> = Mutex::new(None);
    let raw = {
        let mut session = SESSION.lock();
        if session.is_none() {
            let agent = USER_AGENT.encode_utf16().chain([0]).collect::<Vec<_>>();
            // SAFETY: The user agent is NUL-terminated; Windows supplies proxy and trust settings.
            *session = Some(Handle::new(unsafe {
                WinHttpOpen(
                    agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    null(),
                    null(),
                    WINHTTP_FLAG_ASYNC,
                )
            })?);
        }
        session.as_ref().unwrap().raw()
    };
    // SAFETY: Once initialized, SESSION is never closed or replaced, so raw remains
    // live after unlocking. The host is NUL-terminated.
    Handle::new(unsafe { WinHttpConnect(raw, host.as_ptr(), port, 0) })
}

fn millis(duration: Duration) -> i32 {
    duration.as_millis().clamp(1, i32::MAX as u128) as i32
}

fn install_callback(request: &Handle, signals: &Arc<Signals>) -> NativeResult<usize> {
    // Before any I/O, assign an owned context so cancellation before send is safe as well.
    let raw = Arc::into_raw(signals.clone());
    let context = raw as usize;
    // SAFETY: WinHTTP copies the pointer-sized context value from a live local variable.
    if unsafe {
        WinHttpSetOption(
            request.raw(),
            WINHTTP_OPTION_CONTEXT_VALUE,
            (&raw const context).cast(),
            size_of::<usize>() as u32,
        )
    } == 0
    {
        let error = last_failure();
        // SAFETY: No callback was installed, so this path still owns the transferred reference.
        drop(unsafe { Arc::from_raw(raw) });
        return Err(error);
    }
    let notifications = WINHTTP_CALLBACK_FLAG_SENDREQUEST_COMPLETE
        | WINHTTP_CALLBACK_FLAG_HEADERS_AVAILABLE
        | WINHTTP_CALLBACK_FLAG_READ_COMPLETE
        | WINHTTP_CALLBACK_FLAG_REQUEST_ERROR
        | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;
    // SAFETY: The request and context are live, and the callback catches unwinding.
    let previous =
        unsafe { WinHttpSetStatusCallback(request.raw(), Some(status_callback), notifications, 0) };
    if previous.is_some_and(|callback| callback as usize == usize::MAX) {
        let error = last_failure();
        // SAFETY: Callback installation failed, so WinHTTP cannot release the reference.
        drop(unsafe { Arc::from_raw(raw) });
        return Err(error);
    }
    Ok(context)
}

fn response_headers(handle: *mut c_void) -> NativeResult<(u16, Headers)> {
    let mut status: u32 = 0;
    let mut length = size_of::<u32>() as u32;
    // SAFETY: The request has received final headers. A numeric query writes one DWORD.
    if unsafe {
        WinHttpQueryHeaders(
            handle,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut length,
            null_mut(),
        )
    } == 0
    {
        return Err(last_failure());
    }
    let mut length = 0;
    // SAFETY: A null output buffer requests the byte count for raw UTF-16 headers.
    let result = unsafe {
        WinHttpQueryHeaders(
            handle,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            null_mut(),
            &mut length,
            null_mut(),
        )
    };
    // SAFETY: Read the previous query's thread-local error code.
    if result != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
        return Err(Failure::Connection);
    }
    let mut buffer = vec![0u16; (length as usize).div_ceil(2)];
    // SAFETY: buffer holds at least length bytes, with the alignment required for UTF-16.
    if unsafe {
        WinHttpQueryHeaders(
            handle,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            buffer.as_mut_ptr().cast(),
            &mut length,
            null_mut(),
        )
    } == 0
    {
        return Err(last_failure());
    }
    let raw = String::from_utf16_lossy(&buffer[..length as usize / 2]);
    let headers = raw
        .trim_end_matches('\0')
        .split("\r\n")
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_owned(), value.trim_matches([' ', '\t']).to_owned()))
        .collect();
    Ok((
        u16::try_from(status).map_err(|_| Failure::Connection)?,
        headers,
    ))
}

impl Read for RunningRequest {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.eof || output.is_empty() {
            return Ok(0);
        }
        let (buffer, length) = {
            let mut signals = self.control.signals.state.lock();
            (
                signals.read_buffer.as_mut_ptr(),
                signals.read_buffer.len().min(output.len()),
            )
        };
        let read = self
            .control
            .run(self.total_deadline, self.io_timeout, |handle| {
                // SAFETY: WinHTTP may write up to length bytes into the context's pinned
                // allocation. It remains live until HANDLE_CLOSING. Rust only reads the
                // buffer after the corresponding READ_COMPLETE notification.
                unsafe { WinHttpReadData(handle, buffer.cast(), length as u32, null_mut()) }
            });
        let count = match read {
            Ok(count) => count as usize,
            Err(error) => {
                self.control.stop(error);
                return Err(error.io_error());
            }
        };
        let signals = self.control.signals.state.lock();
        output[..count].copy_from_slice(&signals.read_buffer[..count]);
        self.eof = count == 0;
        Ok(count)
    }
}

fn set_redirect_policy(request: &Handle, redirects: RedirectPolicy) -> NativeResult<()> {
    let redirect = match redirects {
        RedirectPolicy::Never => WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        RedirectPolicy::NoHttpsDowngrade => WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    };
    request.set_dword_option(WINHTTP_OPTION_REDIRECT_POLICY, redirect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };

    fn suppress_error_dialogs() {
        // SAFETY: All inputs are documented process error-mode flags.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX | SEM_NOGPFAULTERRORBOX)
        };
    }

    fn test_exchange() -> Exchange {
        Exchange {
            host: wide("127.0.0.1").unwrap(),
            port: 443,
            secure: true,
            target: wide("/").unwrap(),
            method: wide("GET").unwrap(),
            headers: wide("").unwrap(),
            length: 0,
            connect_timeout: Duration::from_millis(750),
            io_timeout: Duration::from_millis(250),
            total_timeout: None,
            redirects: RedirectPolicy::NoHttpsDowngrade,
            control: Arc::new(Control::new(Vec::new())),
        }
    }

    #[test]
    fn sending_includes_the_connection_budget_and_saturates() {
        let mut exchange = test_exchange();
        assert_eq!(exchange.send_timeout(), Duration::from_secs(1));
        exchange.connect_timeout = Duration::MAX;
        assert_eq!(exchange.send_timeout(), Duration::MAX);
    }

    #[test]
    fn requests_disable_automatic_windows_logon() {
        suppress_error_dialogs();
        let exchange = test_exchange();
        let connection = connect(&exchange.host, exchange.port).unwrap();
        let request = exchange.open_request(&connection).unwrap();
        let mut policy = 0u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: The request is live and policy is a writable DWORD.
        let queried = unsafe {
            WinHttpQueryOption(
                request.raw(),
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                (&raw mut policy).cast(),
                &mut size,
            )
        };
        assert_ne!(queried, 0);
        assert_eq!(size, size_of::<u32>() as u32);
        assert_eq!(policy, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH);
    }

    #[test]
    fn cleanup_releases_closed_connections_ahead_of_a_stalled_request() {
        suppress_error_dialogs();
        let (sender, receiver) = mpsc::channel();
        let host = wide("127.0.0.1").unwrap();
        // A long deadline makes reaching it a test failure, not a way to pass.
        let deadline = Instant::now() + Duration::from_secs(30);
        let enqueue = |closed: bool| {
            let signals = Control::new(Vec::new()).signals;
            signals.state.lock().cleanup = Some(sender.clone());
            if closed {
                signals.handle_closed();
            }
            let weak = Arc::downgrade(&signals);
            sender
                .send(CleanupMessage::Pending(PendingClose {
                    _connection: connect(&host, 443).unwrap(),
                    signals,
                    deadline,
                }))
                .unwrap();
            weak
        };
        let stalled = enqueue(false);
        let worker = std::thread::spawn(move || reap_connections(receiver));
        let closes_later = enqueue(false);
        let already_closed = enqueue(true);
        // When the later, already closed item is released, the worker has
        // processed both earlier items and is still waiting on their callbacks.
        wait_until_released(&already_closed);
        closes_later.upgrade().unwrap().handle_closed();
        wait_until_released(&closes_later);
        stalled.upgrade().unwrap().handle_closed();
        wait_until_released(&stalled);

        drop(sender);
        worker.join().unwrap();
    }

    #[test]
    fn https_redirect_policy_is_set_and_closing_releases_callback_context() {
        suppress_error_dialogs();
        let agent = wide(USER_AGENT).unwrap();
        // SAFETY: User agent is NUL-terminated and the remaining arguments request automatic proxy settings.
        let session = Handle::new(unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                WINHTTP_FLAG_ASYNC,
            )
        })
        .unwrap();
        let host = wide("127.0.0.1").unwrap();
        // SAFETY: The parent handle is live and the host is NUL-terminated. Connect only creates a handle.
        let connection =
            Handle::new(unsafe { WinHttpConnect(session.raw(), host.as_ptr(), 80, 0) }).unwrap();
        let target = wide("/").unwrap();
        // SAFETY: The parent and target remain live, and this call creates a request without sending it.
        let request = Handle::new(unsafe {
            WinHttpOpenRequest(
                connection.raw(),
                null(),
                target.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            )
        })
        .unwrap();
        set_redirect_policy(&request, RedirectPolicy::NoHttpsDowngrade).unwrap();
        let mut policy = 0u32;
        let mut size = 4;
        // SAFETY: The HTTPS request is live and policy is a writable DWORD.
        let queried = unsafe {
            WinHttpQueryOption(
                request.raw(),
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&raw mut policy).cast(),
                &mut size,
            )
        };
        assert_ne!(queried, 0);
        assert_eq!(
            policy,
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP
        );

        let control = Control::new(vec![1, 2, 3]);
        let signals = Arc::downgrade(&control.signals);
        install_callback(&request, &control.signals).unwrap();
        control.bind(request).unwrap();
        control.cancel();
        drop(control);
        wait_until_released(&signals);
    }

    fn wait_until_released(signals: &Weak<Signals>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while signals.strong_count() != 0 {
            assert!(
                Instant::now() < deadline,
                "context still held after handle closure"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
