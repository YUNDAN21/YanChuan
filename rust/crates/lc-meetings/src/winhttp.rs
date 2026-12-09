use std::ffi::c_void;
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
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
            drop(unsafe { Arc::from_raw(raw) });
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

struct RunningRequest {
    control: Arc<Control>,
    _connection: Handle,
    _session: Handle,
    total_deadline: Option<Instant>,
    io_timeout: Duration,
    eof: bool,
}

impl Drop for RunningRequest {
    fn drop(&mut self) {
        // Close descendants before their parent handles.
        drop(self.control.gate.lock().handle.take());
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
        let agent = USER_AGENT.encode_utf16().chain([0]).collect::<Vec<_>>();
        // SAFETY: The user agent is NUL-terminated; proxy settings and trust roots are supplied by Windows.
        let session = Handle::new(unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                WINHTTP_FLAG_ASYNC,
            )
        })?;
        let connect_ms = millis(self.connect_timeout);
        let io_ms = millis(self.io_timeout);
        // SAFETY: session is live, and all timeout arguments are finite milliseconds.
        if unsafe { WinHttpSetTimeouts(session.raw(), connect_ms, connect_ms, io_ms, io_ms) } == 0 {
            return Err(last_failure());
        }
        // SAFETY: session outlives connection and host is NUL-terminated.
        let connection = Handle::new(unsafe {
            WinHttpConnect(session.raw(), self.host.as_ptr(), self.port, 0)
        })?;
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
        set_redirect_policy(&request, self.redirects)?;
        let context = install_callback(&request, &self.control.signals)?;
        let running = RunningRequest {
            control: self.control,
            _connection: connection,
            _session: session,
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
    // SAFETY: request is live and this option expects a pointer to a DWORD.
    if unsafe {
        WinHttpSetOption(
            request.raw(),
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const redirect).cast(),
            4,
        )
    } == 0
    {
        return Err(last_failure());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };

    #[test]
    fn sending_includes_the_connection_budget_and_saturates() {
        let mut exchange = Exchange {
            host: wide("localhost").unwrap(),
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
        };
        assert_eq!(exchange.send_timeout(), Duration::from_secs(1));
        exchange.connect_timeout = Duration::MAX;
        assert_eq!(exchange.send_timeout(), Duration::MAX);
    }

    #[test]
    fn https_redirect_policy_is_set_and_closing_releases_callback_context() {
        // SAFETY: All inputs are documented process error-mode flags.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX | SEM_NOGPFAULTERRORBOX)
        };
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
        let deadline = Instant::now() + Duration::from_secs(2);
        while signals.strong_count() != 0 {
            assert!(
                Instant::now() < deadline,
                "WinHTTP kept the callback context after handle closure"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
