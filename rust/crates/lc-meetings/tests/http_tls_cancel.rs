#![cfg(windows)]

use std::io::{self, Read};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::http_transport::{HttpClient, HttpRequest, RedirectPolicy, WinHttpClient};

#[path = "support/http_cancel.rs"]
mod support;
use support::{
    CANCEL_LIMIT, Disconnect, TLS_BUDGET, TLS_CLOSE_LIMIT, WAIT, accept, ai_client,
    assert_cancel_cycles, assert_disconnected_within, handles, listener, successful_request,
    thread_count,
};

static SERIAL: Mutex<()> = Mutex::new(());

fn client_hello(listener: &TcpListener) -> io::Result<TcpStream> {
    let mut stream = accept(listener);
    let mut header = [0; 6];
    stream.read_exact(&mut header)?;
    // TLS handshake record (22), legacy TLS version, ClientHello (1).
    assert_eq!(header[0], 22, "expected a TLS handshake record");
    assert_eq!(header[1], 3, "expected a TLS record version");
    assert_eq!(header[5], 1, "expected ClientHello");
    // Leave the handshake unanswered until the client closes the connection.
    Ok(stream)
}

fn handshake_total_timeout(transport: &dyn HttpClient) {
    let listener = listener();
    let total = Duration::from_millis(500);
    let exchange = transport
        .prepare(HttpRequest {
            method: "POST".into(),
            url: format!(
                "https://{}/v1/chat/completions",
                listener.local_addr().unwrap()
            ),
            headers: vec![],
            body: b"{}".to_vec(),
            connect_timeout: WAIT,
            io_timeout: WAIT,
            total_timeout: Some(total),
            redirects: RedirectPolicy::Never,
        })
        .unwrap();
    thread::scope(|scope| {
        let started = Instant::now();
        let request = scope.spawn(|| exchange.send());
        let stream = match client_hello(&listener) {
            Ok(stream) => stream,
            Err(error) => {
                let result = request.join().unwrap();
                panic!(
                    "TLS peer closed or stalled before ClientHello: {error}; native error: {:?}; elapsed: {:?}",
                    result.err(),
                    started.elapsed()
                );
            }
        };
        let error = request.join().unwrap().err().expect("expected timeout");
        assert_eq!(error.code, "http_timeout");
        assert!(started.elapsed() >= total);
        assert!(started.elapsed() < total + CANCEL_LIMIT);
        assert_disconnected_within(stream, TLS_CLOSE_LIMIT);
    });
}

#[test]
fn tls_handshake_cancel_releases_requests() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let transport: Arc<dyn HttpClient> = Arc::new(WinHttpClient);
    let listener = listener();
    let client = ai_client(
        format!("https://{}/v1", listener.local_addr().unwrap()),
        Arc::clone(&transport),
    );
    assert_cancel_cycles(
        &listener,
        &client,
        transport,
        client_hello,
        Disconnect::Deferred,
        TLS_BUDGET,
    );
}

#[test]
fn tls_handshake_obeys_total_timeout() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    handshake_total_timeout(&WinHttpClient);
}

#[test]
fn loopback_recovery_fixture_and_resource_sampler_work() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    successful_request(Arc::new(WinHttpClient));
    let baseline = thread_count();
    assert!(handles() > 0);
    thread::scope(|scope| {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let worker = scope.spawn(move || wait.recv().unwrap());
        let active = thread_count();
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(
            active > baseline,
            "resource sampler missed the active worker"
        );
    });
}
