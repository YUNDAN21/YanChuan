use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::chat::ChatMessageInput;
use lc_meetings::client::{HttpSummaryClient, SummarySettings};
use lc_meetings::http_transport::HttpClient;
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessHandleCount,
};

pub const WAIT: Duration = Duration::from_secs(4);
pub const CANCEL_LIMIT: Duration = Duration::from_secs(1);
/// The process-wide WinHTTP session finishes a cancelled TLS handshake in the
/// background (about 7.5 s on Windows 11). The caller is released within
/// `CANCEL_LIMIT`; the peer socket must still close within this limit.
pub const TLS_CLOSE_LIMIT: Duration = Duration::from_secs(15);

/// When the loopback peer must observe the cancelled connection closing.
// Each test crate that includes this module uses only some variants.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub enum Disconnect {
    /// Within `CANCEL_LIMIT` of the cancellation.
    Prompt,
    /// Within `TLS_CLOSE_LIMIT`, checked before resource sampling.
    Deferred,
}

/// Cancellation cycles and the resource growth they may leave behind.
#[derive(Clone, Copy)]
pub struct CycleBudget {
    pub cycles: usize,
    pub handle_growth: u32,
    pub thread_growth: usize,
}

/// Plain HTTP cancellation must leave no native residue.
#[allow(dead_code)]
pub const STRICT_BUDGET: CycleBudget = CycleBudget {
    cycles: 64,
    handle_growth: 4,
    thread_growth: 0,
};

/// Cancelled TLS handshakes grow WinHTTP's thread pool and Schannel caches up
/// to a fixed size (about 16 handles on Windows 11, flat from 256 to 512
/// cycles). A per-request leak grows by at least one handle per cycle.
#[allow(dead_code)]
pub const TLS_BUDGET: CycleBudget = CycleBudget {
    cycles: 128,
    handle_growth: 32,
    thread_growth: 4,
};

pub fn listener() -> TcpListener {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };
    // SAFETY: All inputs are documented process error-mode flags.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

pub fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(WAIT)).unwrap();
                stream.set_write_timeout(Some(WAIT)).unwrap();
                return stream;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "loopback connection missing");
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("accept loopback connection: {error}"),
        }
    }
}

pub fn assert_disconnected(stream: TcpStream) {
    assert_disconnected_within(stream, CANCEL_LIMIT);
}

pub fn assert_disconnected_within(stream: TcpStream, limit: Duration) {
    observe_disconnect(stream, Instant::now() + limit)
}

fn check_close_time(observed: Instant, deadline: Instant) {
    assert!(observed <= deadline, "loopback socket closed too late");
}

fn observe_disconnect(mut stream: TcpStream, deadline: Instant) {
    let mut bytes = [0; 4096];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("socket still open at deadline");
        stream.set_read_timeout(Some(remaining)).unwrap();
        match stream.read(&mut bytes) {
            Ok(0) => return check_close_time(Instant::now(), deadline),
            Ok(_) => assert!(Instant::now() < deadline, "loopback socket remains open"),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                ) =>
            {
                return check_close_time(Instant::now(), deadline);
            }
            Err(error) => panic!("loopback socket did not close: {error}"),
        }
    }
}

pub fn ai_client(base_url: String, transport: Arc<dyn HttpClient>) -> HttpSummaryClient {
    HttpSummaryClient::new(
        SummarySettings {
            base_url,
            model: "fixture-model".into(),
            api_key: "fixture".into(),
            system_prompt: "fixture".into(),
            protocol: "chat_completions".into(),
            reasoning_effort: "default".into(),
            timeout: WAIT,
        },
        transport,
    )
    .unwrap()
}

fn cancel_request(
    listener: &TcpListener,
    client: &HttpSummaryClient,
    receive: impl Fn(&TcpListener) -> io::Result<TcpStream>,
    disconnect: Disconnect,
    lingering: &mut Vec<thread::JoinHandle<()>>,
) -> Duration {
    let cancelled = AtomicBool::new(false);
    thread::scope(|scope| {
        let request = scope.spawn(|| {
            client.chat_cancellable(
                &[ChatMessageInput {
                    role: "user".into(),
                    content: "fixture request".into(),
                }],
                &cancelled,
            )
        });
        let stream = match receive(listener) {
            Ok(stream) => stream,
            Err(error) => panic!(
                "loopback peer closed or stalled before cancellation: {error}; AI result: {:?}",
                request.join().unwrap()
            ),
        };
        let started = Instant::now();
        cancelled.store(true, Ordering::Release);
        let limit = match disconnect {
            Disconnect::Prompt => CANCEL_LIMIT,
            Disconnect::Deferred => TLS_CLOSE_LIMIT,
        };
        let monitor = thread::spawn(move || observe_disconnect(stream, started + limit));
        let error = request.join().unwrap().unwrap_err();
        assert_eq!(error.code, "cancelled");
        let elapsed = started.elapsed();
        assert!(elapsed < CANCEL_LIMIT, "cancellation took {elapsed:?}");
        match disconnect {
            Disconnect::Prompt => monitor.join().unwrap(),
            Disconnect::Deferred => lingering.push(monitor),
        }
        elapsed
    })
}

pub fn successful_request(transport: Arc<dyn HttpClient>) {
    let listener = listener();
    let client = ai_client(
        format!("http://{}/v1", listener.local_addr().unwrap()),
        transport,
    );
    thread::scope(|scope| {
        let request = scope.spawn(|| client.generate("fixture request"));
        let mut stream = accept(&listener);
        read_http_request(&mut stream);
        let reply = r#"{"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        assert_eq!(request.join().unwrap().unwrap(), "ok");
    });
}

// The workspace's frozen windows-sys features omit ToolHelp. Declare the
// three test-only Win32 functions and their documented THREADENTRY32 layout.
#[repr(C)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread_id: u32,
    owner_process_id: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> HANDLE;
    fn Thread32First(snapshot: HANDLE, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: HANDLE, entry: *mut ThreadEntry) -> i32;
}

pub fn thread_count() -> usize {
    const SNAPTHREAD: u32 = 4;
    // SAFETY: SNAPTHREAD creates a snapshot of threads; the PID is ignored.
    let snapshot = unsafe { CreateToolhelp32Snapshot(SNAPTHREAD, 0) };
    assert_ne!(snapshot, INVALID_HANDLE_VALUE);
    // SAFETY: A successful snapshot is an owned Windows handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = ThreadEntry {
        size: std::mem::size_of::<ThreadEntry>() as u32,
        usage: 0,
        thread_id: 0,
        owner_process_id: 0,
        base_priority: 0,
        delta_priority: 0,
        flags: 0,
    };
    // SAFETY: The snapshot is live, entry has the documented size, and
    // GetCurrentProcessId has no arguments.
    let pid = unsafe { GetCurrentProcessId() };
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    let mut count = 0;
    while more != 0 {
        count += usize::from(entry.owner_process_id == pid);
        entry.size = std::mem::size_of::<ThreadEntry>() as u32;
        // SAFETY: The snapshot and writable entry remain live.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    // SAFETY: GetLastError immediately follows the terminating enumeration.
    assert_eq!(unsafe { GetLastError() }, ERROR_NO_MORE_FILES);
    assert!(count > 0);
    count
}

pub fn handles() -> u32 {
    let mut count = 0;
    // SAFETY: The pseudo-handle refers to this process and count is writable.
    assert_ne!(
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
        0
    );
    count
}

pub fn read_http_request(stream: &mut TcpStream) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("POST /v1/chat/completions "));
    let mut length = None;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        if key.eq_ignore_ascii_case("Content-Length") {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).unwrap();
}

pub fn assert_cancel_cycles(
    listener: &TcpListener,
    client: &HttpSummaryClient,
    transport: Arc<dyn HttpClient>,
    receive: impl Fn(&TcpListener) -> io::Result<TcpStream> + Copy,
    disconnect: Disconnect,
    budget: CycleBudget,
) {
    const WARMUP: usize = 8;
    let CycleBudget {
        cycles,
        handle_growth,
        thread_growth,
    } = budget;
    // Allow the two-second native cleanup deadline to expire before sampling.
    const SETTLE: Duration = Duration::from_millis(2200);
    const RETIRE_LIMIT: Duration = Duration::from_secs(20);

    let mut max_cancel = Duration::ZERO;
    let mut lingering = Vec::new();
    for _ in 0..WARMUP {
        max_cancel = max_cancel.max(cancel_request(
            listener,
            client,
            receive,
            disconnect,
            &mut lingering,
        ));
    }
    successful_request(Arc::clone(&transport));
    // Sockets still closing in the background would inflate the samples.
    drain_disconnects(&mut lingering);
    thread::sleep(SETTLE);
    let baseline_threads = thread_count();
    let baseline_handles = handles();

    for _ in 0..cycles {
        max_cancel = max_cancel.max(cancel_request(
            listener,
            client,
            receive,
            disconnect,
            &mut lingering,
        ));
    }
    successful_request(transport);
    drain_disconnects(&mut lingering);
    thread::sleep(SETTLE);

    // Idle Windows thread-pool workers retire on their own. Keep sampling for a
    // bounded time so transient pool growth is not mistaken for a leak.
    let sampling = Instant::now();
    let deadline = sampling + RETIRE_LIMIT;
    let (remaining_threads, remaining_handles) = loop {
        let sample = (thread_count(), handles());
        let within = sample.0 <= baseline_threads + thread_growth
            && sample.1 <= baseline_handles + handle_growth;
        if within || Instant::now() >= deadline {
            break sample;
        }
        thread::sleep(Duration::from_millis(250));
    };
    eprintln!(
        "after {WARMUP} warmup and {cycles} cancellation cycles: threads {baseline_threads} -> {remaining_threads}, handles {baseline_handles} -> {remaining_handles}, max cancel {max_cancel:?}, settled after {:?}",
        sampling.elapsed()
    );
    assert!(
        remaining_handles <= baseline_handles + handle_growth,
        "process handles grew by more than {handle_growth}: {baseline_handles} -> {remaining_handles}"
    );
    assert!(
        remaining_threads <= baseline_threads + thread_growth,
        "process threads grew by more than {thread_growth}: {baseline_threads} -> {remaining_threads}"
    );
}

fn drain_disconnects(lingering: &mut Vec<thread::JoinHandle<()>>) {
    for monitor in lingering.drain(..) {
        monitor.join().unwrap();
    }
}

#[test]
fn absolute_deadlines_are_independent_of_collection_order() {
    let start = Instant::now();
    let closed = start + Duration::from_millis(15100);
    check_close_time(closed, start + Duration::from_millis(200) + TLS_CLOSE_LIMIT);
    assert!(
        std::panic::catch_unwind(|| check_close_time(closed, start + TLS_CLOSE_LIMIT)).is_err()
    );
}
