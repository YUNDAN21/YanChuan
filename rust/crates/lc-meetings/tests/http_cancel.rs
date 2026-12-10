#![cfg(windows)]

use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use lc_meetings::http_transport::{HttpClient, WinHttpClient};

#[path = "support/http_cancel.rs"]
mod support;
use support::{
    Disconnect, STRICT_BUDGET, accept, ai_client, assert_cancel_cycles, handles, listener,
    read_http_request, successful_request, thread_count,
};

// Process handle and thread samples must not overlap another test.
static SERIAL: Mutex<()> = Mutex::new(());

fn waiting_for_response_headers(listener: &TcpListener) -> io::Result<TcpStream> {
    let mut stream = accept(listener);
    read_http_request(&mut stream);
    // The request body has arrived; withhold the entire response while the
    // client enters WinHttpReceiveResponse.
    thread::sleep(Duration::from_millis(40));
    Ok(stream)
}

#[test]
fn http_header_wait_cancel_releases_requests() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let transport: Arc<dyn HttpClient> = Arc::new(WinHttpClient);
    let listener = listener();
    let client = ai_client(
        format!("http://{}/v1", listener.local_addr().unwrap()),
        Arc::clone(&transport),
    );
    assert_cancel_cycles(
        &listener,
        &client,
        transport,
        waiting_for_response_headers,
        Disconnect::Prompt,
        STRICT_BUDGET,
    );
}

#[test]
fn successful_requests_do_not_accumulate_handles() {
    // Translation issues one request per sentence, so per-request native
    // leftovers would grow without bound over a long meeting.
    const WARMUP: usize = 8;
    const REQUESTS: usize = 200;
    const HANDLE_GROWTH_LIMIT: u32 = 4;
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let transport: Arc<dyn HttpClient> = Arc::new(WinHttpClient);
    for _ in 0..WARMUP {
        successful_request(Arc::clone(&transport));
    }
    thread::sleep(Duration::from_millis(2200));
    let (baseline_handles, baseline_threads) = (handles(), thread_count());
    for _ in 0..REQUESTS {
        successful_request(Arc::clone(&transport));
    }
    thread::sleep(Duration::from_millis(2200));
    let (remaining_handles, remaining_threads) = (handles(), thread_count());
    eprintln!(
        "after {REQUESTS} successful requests: threads {baseline_threads} -> {remaining_threads}, handles {baseline_handles} -> {remaining_handles}"
    );
    assert!(
        remaining_handles <= baseline_handles + HANDLE_GROWTH_LIMIT,
        "process handles grew by more than {HANDLE_GROWTH_LIMIT}: {baseline_handles} -> {remaining_handles}"
    );
    assert!(
        remaining_threads <= baseline_threads,
        "process threads grew: {baseline_threads} -> {remaining_threads}"
    );
}
