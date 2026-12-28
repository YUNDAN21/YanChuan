#![cfg(windows)]

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Once, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::http_transport::{
    API_RESPONSE_LIMIT, Headers, HttpClient, HttpRequest, HttpResponse, RedirectPolicy, USER_AGENT,
    WinHttpClient,
};
use lc_meetings::model_catalog::{ModelCatalogSettings, list_api_models};

const WAIT: Duration = Duration::from_secs(4);
const API_KEY: &str = "fixture-key";

struct Server {
    base: String,
    worker: thread::JoinHandle<()>,
}

impl Server {
    fn start(run: impl FnOnce(TcpListener) + Send + 'static) -> Self {
        static ERROR_MODE: Once = Once::new();
        ERROR_MODE.call_once(|| {
            use windows_sys::Win32::System::Diagnostics::Debug::{
                SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
            };
            // SAFETY: All inputs are documented process error-mode flags.
            unsafe {
                SetErrorMode(
                    SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX | SEM_NOGPFAULTERRORBOX,
                )
            };
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let worker = thread::spawn(move || run(listener));
        Self { base, worker }
    }

    fn scripted(replies: Vec<Reply>) -> (Self, mpsc::Receiver<Received>) {
        let (calls, received) = mpsc::channel();
        let server = Self::start(move |listener| {
            for reply in replies {
                let mut stream = accept(&listener);
                calls.send(read_request(&mut stream)).unwrap();
                reply.send(&mut stream);
            }
        });
        (server, received)
    }

    fn finish(self) {
        self.worker.join().unwrap();
    }
}

fn accept(listener: &TcpListener) -> TcpStream {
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
                assert!(Instant::now() < deadline, "loopback request did not arrive");
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("fixture accept: {error}"),
        }
    }
}

struct Received {
    target: String,
    headers: Headers,
    body: Vec<u8>,
}

impl Received {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }
}

fn read_request(stream: &mut TcpStream) -> Received {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let target = line.split_whitespace().nth(1).unwrap().to_owned();
    let mut headers = Vec::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        headers.push((name.to_owned(), value.trim().to_owned()));
    }
    let mut request = Received {
        target,
        headers,
        body: Vec::new(),
    };
    let length = request
        .header("Content-Length")
        .map_or(0, |value| value.parse().unwrap());
    request.body.resize(length, 0);
    reader.read_exact(&mut request.body).unwrap();
    request
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

impl Reply {
    fn new(status: u16, body: impl AsRef<[u8]>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.as_ref().to_vec(),
        }
    }

    fn header(mut self, key: &'static str, value: &'static str) -> Self {
        self.headers.push((key, value));
        self
    }

    fn send(self, stream: &mut TcpStream) {
        write!(
            stream,
            "HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status,
            self.body.len()
        )
        .unwrap();
        for (name, value) in self.headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        stream.write_all(b"\r\n").unwrap();
        // WinHTTP can legitimately close as soon as it sees an error status or size limit.
        let _ = stream.write_all(&self.body);
    }
}

fn request(url: String, redirects: RedirectPolicy) -> HttpRequest {
    HttpRequest {
        url,
        method: "GET".into(),
        headers: Vec::new(),
        body: Vec::new(),
        connect_timeout: WAIT,
        io_timeout: WAIT,
        total_timeout: Some(WAIT),
        redirects,
    }
}

fn catalog(base_url: &str, api_key: &str, protocol: &str) -> ModelCatalogSettings {
    ModelCatalogSettings {
        base_url: base_url.into(),
        api_key: api_key.into(),
        protocol: protocol.into(),
    }
}

fn discover(settings: &ModelCatalogSettings) -> lc_meetings::Result<Vec<String>> {
    let client = WinHttpClient;
    list_api_models(&client, settings, &*client.cancellation_scope())
}

fn transport_error(result: lc_meetings::Result<HttpResponse>) -> lc_meetings::MeetingError {
    result.err().expect("expected a transport error")
}

#[test]
fn test_discovery_uses_draft_without_model_and_correct_auth() {
    for (protocol, suffix) in [
        ("chat_completions", "/chat/completions"),
        ("responses", "/responses"),
        ("anthropic", "/messages"),
    ] {
        let (server, calls) = Server::scripted(vec![Reply::new(
            200,
            r#"{"data":[{"id":"z-model"},{"id":" a-model "},{"id":"a-model"}]}"#,
        )]);
        let base = format!("{}/gateway/v1{suffix}", server.base);
        assert_eq!(
            discover(&catalog(&base, API_KEY, protocol)).unwrap(),
            ["a-model", "z-model"]
        );
        let request = calls.recv_timeout(WAIT).unwrap();
        assert_eq!(request.header("Accept"), Some("application/json"));
        assert_eq!(request.header("User-Agent"), Some(USER_AGENT));
        if protocol == "anthropic" {
            assert_eq!(request.header("x-api-key"), Some(API_KEY));
            assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
            assert!(request.header("Authorization").is_none());
            assert_eq!(request.target, "/gateway/v1/models?limit=1000");
        } else {
            assert_eq!(request.header("Authorization"), Some("Bearer fixture-key"));
            assert_eq!(request.target, "/gateway/v1/models");
        }
        server.finish();
    }
}

#[test]
fn test_anthropic_paging_and_deduplication() {
    for (protocol, target) in [
        (
            "anthropic",
            "/v1/models?limit=1000&after_id=%E6%B8%B8%E6%A0%87+%2F%2B",
        ),
        ("responses", "/v1/models?after=%E6%B8%B8%E6%A0%87+%2F%2B"),
    ] {
        let (server, calls) = Server::scripted(vec![
            Reply::new(
                200,
                r#"{"data":[{"id":"ﬃ"},{"id":"ß1"},{"id":"张"},{"id":"ABC"}],"has_more":true,"last_id":"游标 /+"}"#,
            ),
            Reply::new(
                200,
                r#"{"data":[{"id":"S2"},{"id":"ﬃ"},{"id":"éclair"}],"has_more":false}"#,
            ),
        ]);
        let models = discover(&catalog(&server.base, API_KEY, protocol)).unwrap();
        assert_eq!(models, ["ABC", "ﬃ", "S2", "ß1", "éclair", "张"]);
        calls.recv_timeout(WAIT).unwrap();
        assert_eq!(calls.recv_timeout(WAIT).unwrap().target, target);
        server.finish();
    }
}

#[test]
fn test_error_body_and_redirect_do_not_expose_credentials() {
    for status in [401, 403, 404, 405, 429, 500, 302, 307] {
        let (server, calls) = Server::scripted(vec![
            Reply::new(status, "fixture-key sensitive server body")
                .header("Location", "/must-not-follow"),
        ]);
        let error = discover(&catalog(&server.base, API_KEY, "chat_completions")).unwrap_err();
        assert_eq!(error.code, "request_failed");
        assert!(error.message.contains(&format!("HTTP {status}")));
        if status == 500 {
            assert_eq!(error.message, "获取模型列表：服务请求失败（HTTP 500）。");
        }
        assert!(!error.message.contains(API_KEY));
        assert_eq!(calls.recv_timeout(WAIT).unwrap().target, "/v1/models");
        server.finish();
        assert!(calls.try_recv().is_err());
    }
}

#[test]
fn model_catalog_cross_host_redirect_does_not_send_credentials() {
    let target = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    target.set_nonblocking(true).unwrap();
    let port = target.local_addr().unwrap().port();
    let origin = Server::start(move |listener| {
        let mut stream = accept(&listener);
        let request = read_request(&mut stream);
        assert_eq!(request.header("Authorization"), Some("Bearer fixture-key"));
        write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ).unwrap();
    });
    let error = discover(&catalog(&origin.base, API_KEY, "chat_completions")).unwrap_err();
    assert_eq!(error.message, "获取模型列表：服务请求失败（HTTP 302）。");
    origin.finish();
    assert!(matches!(target.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
}

#[test]
fn test_safe_http_classification_for_all_operations() {
    // In step 2 model discovery is the AI operation wired to WinHTTP.
    for (status, header, value, detail) in [
        (
            403,
            "Content-Type",
            "TEXT/HTML; charset=UTF-8",
            "请求被网关或防护页面拦截，请检查服务端访问规则",
        ),
        (
            403,
            "cf-mitigated",
            "challenge",
            "请求被网关或防护页面拦截，请检查服务端访问规则",
        ),
        (
            403,
            "Content-Type",
            "application/json",
            "访问被拒绝，请检查 API 密钥权限及服务端访问规则",
        ),
        (
            401,
            "Content-Type",
            "application/json",
            "认证失败，请检查 API 密钥",
        ),
        (
            404,
            "Content-Type",
            "application/json",
            "该 API 未提供模型列表接口，可手动填写模型",
        ),
    ] {
        let (server, calls) =
            Server::scripted(vec![Reply::new(status, API_KEY).header(header, value)]);
        let error = discover(&catalog(&server.base, API_KEY, "anthropic")).unwrap_err();
        assert_eq!(
            error.message,
            format!("获取模型列表：{detail}（HTTP {status}）。")
        );
        assert_eq!(
            calls.recv_timeout(WAIT).unwrap().header("User-Agent"),
            Some(USER_AGENT)
        );
        server.finish();
    }
}

#[test]
fn test_model_catalog_passes_application_identity_gate() {
    let server = Server::start(|listener| {
        let mut stream = accept(&listener);
        let received = read_request(&mut stream);
        let status = if received.header("User-Agent") == Some(USER_AGENT) {
            200
        } else {
            403
        };
        Reply::new(status, r#"{"data":[{"id":"fixture"}]}"#).send(&mut stream);
    });
    assert_eq!(
        discover(&catalog(&server.base, API_KEY, "chat_completions")).unwrap(),
        ["fixture"]
    );
    server.finish();
}

#[test]
fn test_invalid_payload_is_actionable() {
    for (payload, message) in [
        ("invalid json", "模型列表响应不是有效 JSON。"),
        ("[]", "API 返回的模型列表格式不正确，可手动填写模型。"),
        (
            r#"{"data":{}}"#,
            "API 返回的模型列表格式不正确，可手动填写模型。",
        ),
        (r#"{"data":[{}]}"#, "API 返回的模型列表缺少有效模型 ID。"),
        (
            r#"{"data":[{"id":"contains-fixture-key"}]}"#,
            "API 返回了无效的模型 ID。",
        ),
        (r#"{"data":[{"id":" "}]}"#, "API 返回了无效的模型 ID。"),
        (
            r#"{"data":[],"has_more":true,"last_id":""}"#,
            "模型列表分页信息无效，请手动填写模型。",
        ),
    ] {
        let (server, _calls) = Server::scripted(vec![Reply::new(200, payload)]);
        assert_eq!(
            discover(&catalog(&server.base, API_KEY, "anthropic"))
                .unwrap_err()
                .message,
            message
        );
        server.finish();
    }
}

#[test]
fn test_empty_list_and_repeated_cursor() {
    let (server, _calls) = Server::scripted(vec![Reply::new(200, r#"{"data":[]}"#)]);
    assert!(
        discover(&catalog(&server.base, "", "chat_completions"))
            .unwrap()
            .is_empty()
    );
    server.finish();
    let response = r#"{"data":[{"id":"a"}],"has_more":true,"last_id":"a"}"#;
    let (server, calls) =
        Server::scripted(vec![Reply::new(200, response), Reply::new(200, response)]);
    assert_eq!(
        discover(&catalog(&server.base, "", "anthropic"))
            .unwrap_err()
            .message,
        "模型列表分页信息无效，请手动填写模型。"
    );
    server.finish();
    assert_eq!(calls.try_iter().count(), 2);
}

#[test]
fn test_model_list_rejects_more_than_twenty_pages() {
    let replies = (0..20)
        .map(|index| {
            Reply::new(
                200,
                format!(r#"{{"data":[],"has_more":true,"last_id":"page-{index}"}}"#),
            )
        })
        .collect();
    let (server, calls) = Server::scripted(replies);
    assert_eq!(
        discover(&catalog(&server.base, "", "responses"))
            .unwrap_err()
            .message,
        "模型列表分页过多，请手动填写模型。"
    );
    server.finish();
    assert_eq!(calls.try_iter().count(), 20);
}

#[test]
fn test_invalid_header_never_echoes_draft_key() {
    let error = discover(&catalog(
        "invalid address",
        "fixture-key\ninjected",
        "anthropic",
    ))
    .unwrap_err();
    assert_eq!(error.message, "API 密钥包含无效字符，请重新填写。");
}

#[test]
fn test_model_catalog_limit_is_four_mib_inclusive() {
    for size in [API_RESPONSE_LIMIT, API_RESPONSE_LIMIT + 1] {
        let mut body = br#"{"data":[{"id":"fit"}]}"#.to_vec();
        body.resize(size, b' ');
        let (server, _calls) = Server::scripted(vec![Reply::new(200, body)]);
        let models = discover(&catalog(&server.base, API_KEY, "chat_completions"));
        if size == API_RESPONSE_LIMIT {
            assert_eq!(models.unwrap(), ["fit"]);
        } else {
            assert_eq!(
                models.unwrap_err().message,
                "模型列表响应过大，请手动填写模型。"
            );
        }
        server.finish();
    }
}

#[test]
fn test_download_redirect_and_206_stream_preserve_range_and_headers() {
    let (server, calls) = Server::scripted(vec![
        Reply::new(302, "").header("Location", "/cdn/asset"),
        Reply::new(206, "cde").header("Content-Range", "bytes 2-4/5"),
    ]);
    let mut input = request(
        format!("{}/asset", server.base),
        RedirectPolicy::NoHttpsDowngrade,
    );
    input.total_timeout = None;
    input.headers = vec![
        ("Range".into(), "bytes=2-".into()),
        ("Accept-Encoding".into(), "identity".into()),
    ];
    let mut result = WinHttpClient.prepare(input).unwrap().send().unwrap();
    assert_eq!(result.status, 206);
    assert_eq!(result.header("CONTENT-RANGE"), Some("bytes 2-4/5"));
    let mut body = Vec::new();
    result.body.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"cde");
    assert_eq!(calls.recv_timeout(WAIT).unwrap().target, "/asset");
    let redirected = calls.recv_timeout(WAIT).unwrap();
    assert_eq!(redirected.target, "/cdn/asset");
    assert_eq!(redirected.header("Range"), Some("bytes=2-"));
    assert_eq!(redirected.header("Accept-Encoding"), Some("identity"));
    server.finish();
}

#[test]
fn test_shared_session_keeps_requests_cookie_independent() {
    let (server, calls) = Server::scripted(vec![
        Reply::new(200, "").header("Set-Cookie", "fixture=first; Path=/"),
        Reply::new(200, ""),
    ]);
    for _ in 0..2 {
        let input = request(server.base.clone(), RedirectPolicy::Never);
        let mut response = WinHttpClient.prepare(input).unwrap().send().unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body.read(&mut [0; 1]).unwrap(), 0);
        assert_eq!(calls.recv_timeout(WAIT).unwrap().header("Cookie"), None);
    }
    server.finish();
}

#[test]
fn test_shared_session_keeps_concurrent_request_timeouts_independent() {
    let (long_received, long_ready) = mpsc::channel();
    let (release_long, wait_long) = mpsc::channel();
    let long_server = Server::start(move |listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n")
            .unwrap();
        wait_long.recv_timeout(WAIT).unwrap();
        stream.write_all(b"ok").unwrap();
    });
    let short_server = Server::start(|listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n")
            .unwrap();
        assert_peer_closed(stream);
    });
    let mut long = request(long_server.base.clone(), RedirectPolicy::Never);
    long.io_timeout = Duration::from_secs(3);
    long.total_timeout = None;
    let long_worker = thread::spawn(move || {
        catch_unwind(AssertUnwindSafe(|| {
            let mut response = WinHttpClient.prepare(long).unwrap().send().unwrap();
            long_received.send(()).unwrap();
            let mut body = String::new();
            response.body.read_to_string(&mut body).unwrap();
            body
        }))
    });
    long_ready.recv_timeout(WAIT).unwrap();

    let mut short = request(short_server.base.clone(), RedirectPolicy::Never);
    short.io_timeout = Duration::from_millis(250);
    short.total_timeout = None;
    let mut response = WinHttpClient.prepare(short).unwrap().send().unwrap();
    let started = Instant::now();
    assert_eq!(
        response.body.read(&mut [0; 1]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    release_long.send(()).unwrap();
    assert_eq!(long_worker.join().unwrap().unwrap(), "ok");
    short_server.finish();
    long_server.finish();
}

#[test]
fn test_request_body_is_sent_and_error_response_has_status_and_headers() {
    let (server, calls) = Server::scripted(vec![
        Reply::new(401, "sensitive").header("Content-Type", "text/plain"),
    ]);
    let mut input = request(server.base.clone(), RedirectPolicy::Never);
    input.method = "POST".into();
    input
        .headers
        .push(("User-Agent".into(), "placeholder".into()));
    input.body = br#"{"synthetic":true}"#.to_vec();
    let mut result = WinHttpClient.prepare(input).unwrap().send().unwrap();
    assert_eq!(result.status, 401);
    assert_eq!(result.header("content-type"), Some("text/plain"));
    assert_eq!(result.body.read(&mut [0; 1]).unwrap(), 0);
    let received = calls.recv_timeout(WAIT).unwrap();
    assert_eq!(received.body, br#"{"synthetic":true}"#);
    assert_eq!(received.header("User-Agent"), Some(USER_AGENT));
    server.finish();
}

fn assert_peer_closed(mut stream: TcpStream) {
    match stream.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
            ) => {}
        other => panic!("expected the cancelled socket to close, got {other:?}"),
    }
}

#[test]
fn test_cancel_closes_a_request_still_waiting_for_the_provider() {
    let (received, ready) = mpsc::channel();
    let server = Server::start(move |listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        received.send(()).unwrap();
        assert_peer_closed(stream);
    });
    let exchange = WinHttpClient
        .prepare(request(server.base.clone(), RedirectPolicy::Never))
        .unwrap();
    let cancellation = exchange.cancellation();
    let worker = thread::spawn(move || catch_unwind(AssertUnwindSafe(|| exchange.send())));
    ready.recv_timeout(WAIT).unwrap();
    let started = Instant::now();
    cancellation.cancel();
    cancellation.cancel();
    assert_eq!(
        transport_error(worker.join().unwrap().unwrap()).code,
        "cancelled"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    server.finish();
}

#[test]
fn test_cancel_closes_a_request_while_reading_the_body() {
    let server = Server::start(|listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{")
            .unwrap();
        assert_peer_closed(stream);
    });
    let exchange = WinHttpClient
        .prepare(request(server.base.clone(), RedirectPolicy::Never))
        .unwrap();
    let cancellation = exchange.cancellation();
    let (entered, ready) = mpsc::channel();
    let worker = thread::spawn(move || {
        catch_unwind(AssertUnwindSafe(|| {
            let mut response = exchange.send().unwrap();
            entered.send(()).unwrap();
            let mut bytes = Vec::new();
            response.body.read_to_end(&mut bytes).unwrap_err().kind()
        }))
    });
    ready.recv_timeout(WAIT).unwrap();
    thread::sleep(Duration::from_millis(40));
    let started = Instant::now();
    cancellation.cancel();
    assert_eq!(
        worker.join().unwrap().unwrap(),
        io::ErrorKind::ConnectionAborted
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    server.finish();
}

#[test]
fn test_request_cancelled_before_sending_never_connects() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let exchange = WinHttpClient
        .prepare(request(url.clone(), RedirectPolicy::Never))
        .unwrap();
    exchange.cancellation().cancel();
    assert_eq!(transport_error(exchange.send()).code, "cancelled");

    let scope = WinHttpClient.cancellation_scope();
    scope.cancel();
    let exchange = WinHttpClient
        .prepare(request(url.clone(), RedirectPolicy::Never))
        .unwrap();
    let cancellation = exchange.cancellation();
    scope.register_exchange(std::sync::Arc::downgrade(&cancellation));
    assert_eq!(transport_error(exchange.send()).code, "cancelled");
    let error = list_api_models(
        &WinHttpClient,
        &catalog(&url, "", "chat_completions"),
        &*scope,
    )
    .unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert_eq!(error.message, "已取消获取模型列表。");
    assert!(matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
}

#[test]
fn test_cancel_scope_interrupts_active_pagination_without_partial_results() {
    let (received, ready) = mpsc::channel();
    let server = Server::start(move |listener| {
        let mut stream = accept(&listener);
        assert_eq!(read_request(&mut stream).target, "/v1/models");
        Reply::new(
            200,
            r#"{"data":[{"id":"retained-only-on-success"}],"has_more":true,"last_id":"a"}"#,
        )
        .send(&mut stream);
        drop(stream);
        let mut stream = accept(&listener);
        assert_eq!(read_request(&mut stream).target, "/v1/models?after=a");
        received.send(()).unwrap();
        assert_peer_closed(stream);
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    });
    let options = catalog(&server.base, API_KEY, "responses");
    let scope = WinHttpClient.cancellation_scope();
    let operation = scope.clone();
    let worker = thread::spawn(move || {
        catch_unwind(AssertUnwindSafe(|| {
            list_api_models(&WinHttpClient, &options, &*operation)
        }))
    });
    ready.recv_timeout(WAIT).unwrap();
    scope.cancel();
    let error = worker.join().unwrap().unwrap().unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert_eq!(error.message, "已取消获取模型列表。");
    server.finish();
}

#[test]
fn test_total_deadline_while_waiting_for_response_headers() {
    let server = Server::start(|listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        assert_peer_closed(stream);
    });
    let mut input = request(server.base.clone(), RedirectPolicy::Never);
    input.total_timeout = Some(Duration::from_millis(225));
    let started = Instant::now();
    let error = transport_error(WinHttpClient.prepare(input).unwrap().send());
    assert_eq!(error.code, "http_timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    server.finish();
}

#[test]
fn test_periodic_response_bytes_do_not_extend_request_forever() {
    let server = Server::start(|listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n")
            .unwrap();
        for _ in 0..60 {
            if stream.write_all(b"x").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    let mut input = request(server.base.clone(), RedirectPolicy::Never);
    input.io_timeout = Duration::from_secs(2);
    input.total_timeout = Some(Duration::from_millis(250));
    let mut response = WinHttpClient.prepare(input).unwrap().send().unwrap();
    let started = Instant::now();
    let mut bytes = Vec::new();
    assert_eq!(
        response.body.read_to_end(&mut bytes).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    server.finish();
}

#[test]
fn test_single_read_timeout_without_asset_total_deadline() {
    let server = Server::start(|listener| {
        let mut stream = accept(&listener);
        read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
            .unwrap();
        assert_peer_closed(stream);
    });
    let mut input = request(server.base.clone(), RedirectPolicy::NoHttpsDowngrade);
    input.io_timeout = Duration::from_millis(250);
    input.total_timeout = None;
    let mut response = WinHttpClient.prepare(input).unwrap().send().unwrap();
    assert_eq!(
        response.body.read(&mut [0; 1]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    server.finish();
}

#[test]
fn test_connect_error_is_mapped_without_leaking_provider_input() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut input = request(base.clone(), RedirectPolicy::Never);
    input.connect_timeout = Duration::from_secs(2);
    assert_eq!(
        transport_error(WinHttpClient.prepare(input).unwrap().send()).code,
        "http_connection_failed"
    );
    assert_eq!(
        discover(&catalog(&base, API_KEY, "chat_completions"))
            .unwrap_err()
            .message,
        "获取模型列表连接失败或超时，请检查地址后重试。"
    );
}

#[test]
fn test_total_deadline_is_shared_across_download_redirects() {
    let server = Server::start(|listener| {
        let mut first = accept(&listener);
        assert_eq!(read_request(&mut first).target, "/start");
        thread::sleep(Duration::from_millis(125));
        Reply::new(302, "")
            .header("Location", "/redirected")
            .send(&mut first);
        drop(first);
        let mut second = accept(&listener);
        assert_eq!(read_request(&mut second).target, "/redirected");
        assert_peer_closed(second);
    });
    let mut input = request(
        format!("{}/start", server.base),
        RedirectPolicy::NoHttpsDowngrade,
    );
    input.total_timeout = Some(Duration::from_millis(400));
    let started = Instant::now();
    assert_eq!(
        transport_error(WinHttpClient.prepare(input).unwrap().send()).code,
        "http_timeout"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    server.finish();
}
