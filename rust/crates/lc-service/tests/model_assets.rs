#[path = "support/http.rs"]
mod http;
mod support;

use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{FakeHttp, Signal};
use lc_meetings::http_transport::{HttpClient, HttpRequest, HttpResponse, RedirectPolicy};
use lc_service::endpoint_assets::{ENDPOINT_CATALOG, EndpointAsset, download_endpoint_asset};
use lc_service::models::{AssetDownload, AssetValidator, ModelManager};
use lc_service::native_assets::{
    NATIVE_CATALOG, NativeAsset, download_verified, validate_native_manifest,
};
use lc_service::{DownloadProgress, ModelDownload, ModelSettings};
use serde_json::json;
use support::Scratch;

fn response(status: u16, range: Option<String>, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status,
        headers: range
            .into_iter()
            .map(|value| ("Content-Range".into(), value))
            .collect(),
        body: Box::new(Cursor::new(body)),
    }
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn no_requests() -> FakeHttp {
    FakeHttp::new(|_, _| panic!("fixture does not require HTTP"))
}

fn model_manager(root: &Path) -> ModelManager {
    ModelManager::with_validator(root, Arc::new(no_requests()), Arc::new(Validators), |_| {})
        .unwrap()
}

struct Validators;

impl AssetValidator for Validators {
    fn native(&self, asset: &NativeAsset, path: &Path) -> bool {
        fs::read_to_string(path).is_ok_and(|text| text == asset.model_size)
    }

    fn endpoint(&self, _: &EndpointAsset, _: &Path) -> bool {
        true
    }
}

#[test]
fn test_empty_inventory_legacy_cache_and_model_selection() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let manager = model_manager(root);
    assert!(
        manager
            .inventory(None)
            .assets
            .iter()
            .all(|asset| !asset.ready)
    );
    let legacy =
        root.join("models/huggingface/modelscope/models/Qwen--Qwen3-ASR-0.6B/snapshots/master");
    fs::create_dir_all(&legacy).unwrap();
    let weights = legacy.join("model.safetensors");
    fs::write(&weights, b"legacy").unwrap();
    assert!(!manager.inventory(None).assets[0].ready);
    assert_eq!(fs::read(&weights).unwrap(), b"legacy");

    let storage = root.join("other");
    manager
        .configure(ModelSettings {
            selected_model: "qwen-1.7b".into(),
            directory: Some(storage.clone()),
            ..ModelSettings::default()
        })
        .unwrap();
    let restored = model_manager(root);
    assert_eq!(restored.settings().selected_model, "qwen-1.7b");
    assert_eq!(restored.settings().storage(root), storage);
    assert_eq!(
        ModelSettings {
            selected_model: "silero".into(),
            ..ModelSettings::default()
        }
        .validate()
        .unwrap_err()
        .message,
        "请选择识别模型"
    );
    assert_eq!(
        ModelSettings {
            directory: Some("relative/path".into()),
            ..ModelSettings::default()
        }
        .validate()
        .unwrap_err()
        .message,
        "模型存放目录须为绝对路径"
    );
}

#[test]
fn test_native_inventory_keeps_selection_directory_and_does_not_accept_legacy_cache() {
    let scratch = Scratch::new();
    let storage = scratch.path().join("自定义 模型目录");
    fs::create_dir(&storage).unwrap();
    let legacy = storage.join("model.safetensors");
    fs::write(&legacy, b"old retained weights").unwrap();
    let settings_path = scratch.path().join("data/model-settings.json");
    ModelSettings {
        selected_model: "qwen-1.7b".into(),
        directory: Some(storage.clone()),
        source: "modelscope".into(),
        ..ModelSettings::default()
    }
    .save(&settings_path)
    .unwrap();
    let manager = model_manager(scratch.path());
    let inventory = manager.inventory(Some("cpu"));
    assert_eq!(inventory.settings.selected_model, "qwen-1.7b");
    assert_eq!(inventory.settings.device, "cpu");
    assert_eq!(inventory.settings.source, "huggingface");
    assert_eq!(inventory.directory, storage);
    assert_eq!(inventory.sources, ["huggingface"]);
    assert_eq!(inventory.runtime, "crispasr-0.8.45-lc1");
    assert_eq!(
        inventory
            .assets
            .iter()
            .map(|asset| asset.id.as_str())
            .collect::<Vec<_>>(),
        ["qwen-0.6b", "qwen-1.7b", "silero", "smart-turn"]
    );
    assert!(
        inventory
            .assets
            .iter()
            .all(|asset| !asset.ready && asset.path.as_os_str().is_empty())
    );
    assert!(inventory.assets[0].name.contains("Q8"));
    assert_eq!(fs::read(legacy).unwrap(), b"old retained weights");
    assert!(
        fs::read_to_string(settings_path)
            .unwrap()
            .contains("\"device\": \"vulkan\"")
    );
}

#[test]
fn test_bad_explicit_file_does_not_replace_saved_configuration() {
    let scratch = Scratch::new();
    let manager = model_manager(scratch.path());
    let settings = ModelSettings {
        selected_model: "qwen-1.7b".into(),
        directory: Some(scratch.path().into()),
        ..ModelSettings::default()
    };
    manager.configure(settings.clone()).unwrap();
    let path = scratch.path().join("data/model-settings.json");
    let previous = fs::read(&path).unwrap();
    let bad_file = scratch.path().join("其他实现.gguf");
    fs::write(&bad_file, b"GGUF\x03").unwrap();
    assert!(
        manager
            .configure(ModelSettings {
                model_file: Some(bad_file),
                ..settings.clone()
            })
            .unwrap_err()
            .message
            .contains("不兼容")
    );
    assert_eq!(fs::read(path).unwrap(), previous);
    assert_eq!(manager.settings(), settings);
}

#[test]
fn gguf_location_prefers_named_native_asset_then_custom_paths() {
    let scratch = Scratch::new();
    let directory = scratch.path().join("native");
    fs::create_dir(&directory).unwrap();
    let asset = &NATIVE_CATALOG[0];
    let preferred = directory.join(asset.filename);
    let custom = scratch.path().join("custom.gguf");
    fs::write(&preferred, "0.6B").unwrap(); // a pinned filename also requires its pinned byte count
    fs::write(&custom, "0.6B").unwrap();
    let manager = model_manager(scratch.path());
    manager
        .configure(ModelSettings {
            directory: Some(scratch.path().into()),
            ..ModelSettings::default()
        })
        .unwrap();
    assert_eq!(manager.inventory(None).assets[0].path, custom);
}

#[test]
fn test_download_resume_validates_response_and_never_replaces_good_target() {
    let payload = b"model-fixture".repeat(100);
    let total = payload.len();
    for mode in [
        "range",
        "ignore-range",
        "wrong-range",
        "corrupt",
        "wrong-end",
        "oversize",
        "http-error",
    ] {
        let scratch = Scratch::new();
        let target = scratch.path().join("模型.gguf");
        let legacy = target.with_extension("gguf.download");
        let partial = scratch.path().join(".lc-downloads/模型.gguf.download");
        let invalid = partial.with_extension("invalid");

        fs::write(&legacy, &payload[..100]).unwrap();
        let expected = payload.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let http = FakeHttp::new(move |request, _| {
            let range = header(&request, "Range").unwrap();
            assert_eq!(header(&request, "Accept-Encoding"), Some("identity"));
            assert_eq!(request.redirects, RedirectPolicy::NoHttpsDowngrade);
            assert_eq!(request.connect_timeout, Duration::from_secs(30));
            assert_eq!(request.io_timeout, Duration::from_secs(30));
            assert_eq!(request.total_timeout, None);
            seen.lock().unwrap().push(range.to_owned());
            if mode == "ignore-range" {
                return Ok(response(200, None, expected.clone()));
            }
            if mode == "http-error" {
                return Ok(HttpResponse {
                    status: 401,
                    headers: vec![],
                    body: Box::new(Unreadable),
                });
            }
            let start = if mode == "wrong-range" { 101 } else { 100 };
            let end = if mode == "wrong-end" {
                total - 2
            } else {
                total - 1
            };
            let mut bytes = expected[100..].to_vec();
            if mode == "corrupt" {
                bytes.fill(b'X');
            }
            if mode == "oversize" {
                bytes.push(0);
            }
            Ok(response(
                206,
                Some(format!("bytes {start}-{end}/{total}")),
                bytes,
            ))
        });
        let scope = http.cancellation_scope();
        let download = AssetDownload::new(&http, scope.as_ref(), &|_| {});
        let call = || {
            download_verified(
                "http://127.0.0.1/model",
                &target,
                total as u64,
                &download,
                &|path| fs::read(path).is_ok_and(|bytes| bytes == payload),
            )
        };
        match mode {
            "range" | "ignore-range" => {
                assert_eq!(call().unwrap(), target);
                assert_eq!(fs::read(&target).unwrap(), payload);
                assert_eq!(call().unwrap(), target);
                assert!(!partial.exists());
            }
            _ => {
                assert!(call().is_err(), "{mode}");
                assert!(!target.exists());
                if mode == "corrupt" {
                    assert_eq!(fs::metadata(invalid).unwrap().len(), total as u64);
                    assert!(!partial.exists());
                } else {
                    assert_eq!(fs::read(partial).unwrap(), payload[..100]);
                }
            }
        }
        assert_eq!(fs::read(legacy).unwrap(), payload[..100]);
        assert_eq!(*requests.lock().unwrap(), ["bytes=100-"]);
    }
}

#[cfg(windows)]
#[test]
fn winhttp_cancellation_resumes_206_and_never_waits_for_error_body() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    use lc_meetings::http_transport::WinHttpClient;

    const BLOCK: usize = 256 * 1024;
    const TOTAL: usize = BLOCK + 5;
    const WAIT: Duration = Duration::from_secs(4);

    lc_ort::suppress_error_dialogs();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let scratch = Scratch::new();
    let destination = scratch.path().join("model.gguf");
    let partial = scratch.path().join(".lc-downloads/model.gguf.download");
    fs::write(destination.with_extension("gguf.download"), b"ab").unwrap();
    let mut expected = b"ab".to_vec();
    expected.extend(std::iter::repeat_n(b'x', BLOCK));
    expected.extend_from_slice(b"end");
    let validate = |path: &Path| fs::read(path).is_ok_and(|bytes| bytes == expected);

    fn accept(listener: &TcpListener, expected_path: &str, range: Option<&str>) -> TcpStream {
        let deadline = Instant::now() + WAIT;
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "fixture request did not arrive");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture accept: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.split_ascii_whitespace().nth(1), Some(expected_path));
        let mut received_range = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("Range")
            {
                received_range = Some(value.trim().to_owned());
            }
        }
        assert_eq!(received_range.as_deref(), range);
        stream
    }

    fn closed(mut stream: TcpStream) {
        match stream.read(&mut [0]) {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) => {}
            other => panic!("expected downloader to close the connection: {other:?}"),
        }
    }

    let url = format!("{base}/native");
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut stream = accept(&listener, "/native", Some("bytes=2-"));
            write!(stream,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-{}/{TOTAL}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                TOTAL - 1, TOTAL - 2,
            ).unwrap();
            stream.write_all(&vec![b'x'; BLOCK]).unwrap();
            closed(stream);

            let range = format!("bytes={}-", BLOCK + 2);
            let mut stream = accept(&listener, "/native", Some(&range));
            stream.write_all(
                b"HTTP/1.1 500 Server Error\r\nContent-Length: 100000\r\nConnection: close\r\n\r\nfixture-provider-body",
            ).unwrap();
            // The rest of the body stays unavailable until the downloader disconnects.
            closed(stream);

            let mut stream = accept(&listener, "/native", Some(&range));
            write!(stream,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{TOTAL}\r\nContent-Length: 3\r\nConnection: close\r\n\r\nend",
                BLOCK + 2, TOTAL - 1,
            ).unwrap();
            let mut stream = accept(&listener, "/endpoint", None);
            stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nonn",
            ).unwrap();
        });

        let cancellation = WinHttpClient.cancellation_scope();
        let (progress, received) = mpsc::channel();
        let worker_cancel = Arc::clone(&cancellation);
        let (complete, outcome) = mpsc::channel();
        let (worker_url, worker_path, worker_validate) = (&url, &destination, &validate);
        scope.spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let observer = |event: ModelDownload| {
                    if matches!(event.progress, Some(DownloadProgress::Native { current, .. })
                        if current == (BLOCK + 2) as u64)
                    {
                        progress.send(()).unwrap();
                    }
                };
                let download = AssetDownload::new(&WinHttpClient, &*worker_cancel, &observer);
                download_verified(
                    worker_url,
                    worker_path,
                    TOTAL as u64,
                    &download,
                    worker_validate,
                )
            }));
            complete.send(result).unwrap();
        });
        let observed = received.recv_timeout(WAIT);
        cancellation.cancel();
        observed.unwrap();
        assert_eq!(
            outcome
                .recv_timeout(WAIT)
                .unwrap()
                .unwrap()
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert_eq!(fs::read(&partial).unwrap(), expected[..BLOCK + 2]);

        let retry = WinHttpClient.cancellation_scope();
        let download = AssetDownload::new(&WinHttpClient, &*retry, &|_| {});
        let attempt = || download_verified(&url, &destination, TOTAL as u64, &download, &validate);
        let failure = attempt().unwrap_err();
        assert_eq!(failure.code, "download_http");
        assert!(failure.message.contains("HTTP 500"));
        assert!(!failure.message.contains("fixture-provider-body"));
        assert_eq!(fs::read(&partial).unwrap(), expected[..BLOCK + 2]);
        assert_eq!(attempt().unwrap(), destination);
        assert_eq!(fs::read(&destination).unwrap(), expected);
        assert!(!partial.exists());

        let endpoint = EndpointAsset {
            url: Box::leak(format!("{base}/endpoint").into_boxed_str()),
            size: 3,
            ..ENDPOINT_CATALOG[0]
        };
        let path = download_endpoint_asset(&endpoint, scratch.path(), &download, &|path| {
            fs::read(path).is_ok_and(|bytes| bytes == b"onn")
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"onn");
        assert!(!path.with_extension("download").exists());
        server.join().unwrap();
    });
}

struct Unreadable;

impl Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("must not read HTTP error bodies")
    }
}

#[test]
fn test_cancel_callback_preserves_partial_then_resumes_without_publishing() {
    let scratch = Scratch::new();
    let target = scratch.path().join("resume.gguf");
    let total = 1024 * 1024;

    let offsets = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&offsets);
    let http = FakeHttp::new(move |request, _| {
        let start = header(&request, "Range").map_or(0, |value| {
            value
                .strip_prefix("bytes=")
                .unwrap()
                .strip_suffix('-')
                .unwrap()
                .parse::<usize>()
                .unwrap()
        });
        seen.lock().unwrap().push(start);
        Ok(response(
            206,
            Some(format!("bytes {start}-{}/{total}", total - 1)),
            vec![b'x'; total - start],
        ))
    });

    let scope = http.cancellation_scope();
    let stop = |_: ModelDownload| scope.cancel();
    let first = AssetDownload::new(&http, scope.as_ref(), &stop);
    let check = |path: &Path| {
        fs::read(path).is_ok_and(|bytes| bytes.len() == total && bytes.iter().all(|b| *b == b'x'))
    };
    let error = download_verified(
        "http://127.0.0.1/model",
        &target,
        total as u64,
        &first,
        &check,
    )
    .unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert!(!target.exists());
    assert_eq!(
        fs::metadata(scratch.path().join(".lc-downloads/resume.gguf.download"))
            .unwrap()
            .len(),
        256 * 1024
    );
    let new_scope = http.cancellation_scope();
    let next = AssetDownload::new(&http, new_scope.as_ref(), &|_| {});
    assert_eq!(
        download_verified(
            "http://127.0.0.1/model",
            &target,
            total as u64,
            &next,
            &check
        )
        .unwrap(),
        target
    );
    assert!(check(&target));
    assert_eq!(*offsets.lock().unwrap(), [0, 256 * 1024]);
}

#[test]
fn test_endpoint_download_size_schema_failure_and_retry() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let path = root.join("endpoint/fixture.onnx");
    let temporary = path.with_extension("download");
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&temporary, b"unrelated").unwrap();
    let payload = b"synthetic-model-fixture".repeat(100);
    let bytes = payload.clone();
    let http = FakeHttp::new(move |_, _| Ok(response(200, None, bytes.clone())));
    let asset = EndpointAsset {
        id: "fixture",
        name: "fixture",
        filename: "fixture.onnx",
        url: "http://127.0.0.1/fixture",
        size: payload.len() as u64,
        required_inputs: &["input_features"],
    };
    let scope = http.cancellation_scope();
    let updates = Mutex::new(Vec::new());
    let observer = |progress| updates.lock().unwrap().push(progress);
    let download = AssetDownload::new(&http, scope.as_ref(), &observer);
    let validate = |candidate: &Path| fs::read(candidate).is_ok_and(|bytes| bytes == payload);
    let existing = root.join("endpoint/other.onnx");
    fs::write(&existing, b"previous-incomplete").unwrap();
    let other = EndpointAsset {
        filename: "other.onnx",
        ..asset
    };
    assert!(
        download_endpoint_asset(&other, root, &download, &validate)
            .unwrap_err()
            .message
            .contains("同名")
    );
    assert_eq!(fs::read(existing).unwrap(), b"previous-incomplete");
    for size in [asset.size - 1, asset.size + 1] {
        let bad = EndpointAsset { size, ..asset };
        assert!(download_endpoint_asset(&bad, root, &download, &validate).is_err());
        assert_eq!(fs::read(&temporary).unwrap(), b"unrelated");
        assert!(!path.exists());
    }
    assert!(download_endpoint_asset(&asset, root, &download, &|_| false).is_err());
    assert_eq!(fs::read(&temporary).unwrap(), b"unrelated");
    assert!(!path.exists());

    assert_eq!(
        download_endpoint_asset(&asset, root, &download, &validate).unwrap(),
        path
    );
    assert_eq!(fs::read(&path).unwrap(), payload);
    assert_eq!(
        updates.lock().unwrap().last().unwrap().progress,
        Some(DownloadProgress::Endpoint {
            current: asset.size,
            total: asset.size
        })
    );
    assert_eq!(
        download_endpoint_asset(&asset, root, &download, &validate).unwrap(),
        path
    );
    assert!(
        updates
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .message
            .contains("跳过")
    );
    assert_eq!(fs::read(&temporary).unwrap(), b"unrelated");
}

#[test]
fn cancellation_wakes_http_read_ignores_late_progress_and_allows_retry() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (updates_tx, updates_rx) = crossbeam_channel::unbounded();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let http = FakeHttp::new(move |_, signal| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: Box::new(BlockedBody {
                    entered: entered_tx.clone(),
                    signal,
                }),
            })
        } else {
            panic!("retry should reuse local assets")
        }
    });
    let manager =
        ModelManager::with_validator(root, Arc::new(http), Arc::new(Validators), move |state| {
            updates_tx.send(state).unwrap();
        })
        .unwrap();
    assert_eq!(manager.start().unwrap().message, "正在准备下载");
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(manager.start().unwrap_err().message, "模型正在下载");
    assert_eq!(
        manager
            .configure(ModelSettings::default())
            .unwrap_err()
            .message,
        "请先完成或取消当前模型下载"
    );
    manager.cancel();
    assert!(!manager.busy());
    assert_eq!(manager.download_state().state, "cancelled");
    assert_eq!(updates_rx.try_iter().last().unwrap().state, "cancelled");

    let storage = root.join("models");
    fs::write(storage.join("working.gguf"), b"0.6B").unwrap();
    let endpoints = storage.join("endpoint");
    fs::create_dir_all(&endpoints).unwrap();
    for asset in ENDPOINT_CATALOG {
        File::create(endpoints.join(asset.filename))
            .unwrap()
            .set_len(asset.size)
            .unwrap();
    }
    manager.start().unwrap();
    let mut states = Vec::new();
    loop {
        let update = updates_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let complete = update.state == "completed";
        assert_ne!(update.state, "failed");
        states.push(update.state);
        if complete {
            break;
        }
    }
    assert_eq!(states.last().unwrap(), "completed");
    manager.close();
    assert!(updates_rx.try_recv().is_err());
    let inventory = manager.inventory(None);
    assert!(inventory.assets[0].ready);
    assert!(!inventory.assets[1].ready);
    assert!(inventory.assets[2..].iter().all(|asset| asset.ready));
}

struct BlockedBody {
    entered: crossbeam_channel::Sender<()>,
    signal: Arc<Signal>,
}

impl Read for BlockedBody {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        self.entered.send(()).unwrap();
        let mut cancelled = self.signal.cancelled.lock();
        self.signal.changed.wait_while_for(
            &mut cancelled,
            |cancelled| !*cancelled,
            Duration::from_secs(5),
        );
        if *cancelled {
            Err(io::Error::from(io::ErrorKind::ConnectionAborted))
        } else {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        }
    }
}

#[test]
fn native_manifest_checks_only_allowlisted_file_names_and_lengths() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let names = [
        "crispasr.dll",
        "ggml.dll",
        "ggml-base.dll",
        "ggml-cpu.dll",
        "ggml-vulkan.dll",
        "msvcp140.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "vcomp140.dll",
        "LICENSE",
        "GGML-LICENSE",
        "THIRD_PARTY_NOTICES.txt",
        "VC-REDIST.txt",
    ];
    for name in names {
        fs::write(root.join(name), b"fixture").unwrap();
    }
    let list: Vec<_> = names
        .iter()
        .map(|name| json!({"name":name, "bytes":7}))
        .collect();
    fs::write(
        root.join("runtime-manifest.json"),
        json!({"files":list}).to_string(),
    )
    .unwrap();
    validate_native_manifest(root).unwrap();
    fs::write(root.join("ggml-base.dll"), b"wrong size").unwrap();
    assert_eq!(
        validate_native_manifest(root).unwrap_err().code,
        "native_library_invalid"
    );
}

#[test]
fn shared_resume_is_exclusive_and_destination_is_never_clobbered() {
    let root = Scratch::new();
    let path = root.path().join("fixture.gguf");
    let partial = path.with_extension("gguf.download");
    fs::write(&partial, b"ab").unwrap();
    let second_path = path.clone();
    let first = FakeHttp::new(move |_, _| {
        let other = no_requests();
        let scope = other.cancellation_scope();
        let download = AssetDownload::new(&other, scope.as_ref(), &|_| {});
        assert!(
            download_verified("fake", &second_path, 4, &download, &|_| true)
                .unwrap_err()
                .message
                .contains("实例")
        );
        Ok(response(206, Some("bytes 2-3/4".into()), b"cd".to_vec()))
    });
    let scope = first.cancellation_scope();
    let download = AssetDownload::new(&first, scope.as_ref(), &|_| {});
    download_verified("fake", &path, 4, &download, &|_| true).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"abcd");
    assert_eq!(fs::read(&partial).unwrap(), b"ab");
    assert!(
        download_verified("fake", &path, 4, &download, &|_| false)
            .unwrap_err()
            .message
            .contains("同名")
    );
    assert_eq!(fs::read(&path).unwrap(), b"abcd");
}

#[test]
fn independent_settings_writers_do_not_reuse_existing_temp() {
    let root = Scratch::new();
    let path = root.path().join("data/model-settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path.with_extension("tmp"), "unrelated").unwrap();
    let a = model_manager(root.path());
    let b = model_manager(root.path());
    std::thread::scope(|scope| {
        for (manager, device) in [(&a, "Vulkan1"), (&b, "cpu")] {
            scope.spawn(move || {
                manager
                    .configure(ModelSettings {
                        device: device.into(),
                        ..ModelSettings::default()
                    })
                    .unwrap()
            });
        }
    });
    assert!(matches!(
        model_manager(root.path()).settings().device.as_str(),
        "Vulkan1" | "cpu"
    ));
    assert_eq!(fs::read(path.with_extension("tmp")).unwrap(), b"unrelated");
}
