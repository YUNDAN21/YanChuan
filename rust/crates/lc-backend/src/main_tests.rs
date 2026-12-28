use super::*;

#[cfg(windows)]
#[path = "desktop_process_tests.rs"]
mod desktop;

use std::sync::atomic::{AtomicUsize, Ordering};

static FIXTURE_ID: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        loop {
            let index = FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "lc-backend-fixtures-{}-{index}",
                std::process::id()
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot create fixtures: {error}"),
            }
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, []).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_parses_python_flags_and_the_ort_override() {
    let options = parse_args(
        [
            "--root",
            "会议/fixture",
            "--native-library=原生.dll",
            "--ort-library=ort.dll",
            "--device",
            "Vulkan1",
            "--verify-pcm",
            "输入.wav",
        ]
        .map(OsString::from),
    )
    .unwrap()
    .unwrap();
    assert_eq!(options.root, Path::new("会议/fixture"));
    assert_eq!(
        options.native_library.as_deref(),
        Some(Path::new("原生.dll"))
    );
    assert_eq!(options.ort_library.as_deref(), Some(Path::new("ort.dll")));
    assert_eq!(options.device.as_deref(), Some("Vulkan1"));
    assert_eq!(options.verify_pcm.as_deref(), Some(Path::new("输入.wav")));
    assert_eq!(options.verify_speed, None);
    assert_eq!(options.verify_loops, None);
    assert_eq!(options.verify_repeat, None);
    let abbreviated = parse_args(["--r=fixtures", "--d=cpu"].map(OsString::from))
        .unwrap()
        .unwrap();
    assert_eq!(abbreviated.device.as_deref(), Some("cpu"));
    assert_eq!(resolve_flag("--ver").unwrap(), "--verify-pcm");
    assert!(parse_args([OsString::from("-h")]).unwrap().is_none());
    assert!(parse_args([]).is_err());
    assert!(parse_args(["--root", "--device", "cpu"].map(OsString::from)).is_err());
    assert!(parse_args(["--root", "fixtures", "--other"].map(OsString::from)).is_err());
}

#[test]
fn replay_flags_require_pcm_and_positive_values() {
    let parse = |flag, value| {
        parse_args(
            [
                "--root",
                "fixture",
                "--verify-pcm",
                "fixture.wav",
                flag,
                value,
            ]
            .map(OsString::from),
        )
    };
    for value in ["0", "-1", "NaN", "inf", "-inf", ""] {
        assert!(parse("--verify-speed", value).is_err());
    }
    for flag in ["--verify-loops", "--verify-repeat"] {
        for value in ["0", "-1", "1.5", "18446744073709551616"] {
            assert!(parse(flag, value).is_err());
        }
        assert_eq!(
            parse_args(["--root", "fixture", flag, "2"].map(OsString::from)).unwrap_err(),
            "verification options require --verify-pcm"
        );
    }
    let valid = parse_args(
        [
            "--root",
            "fixture",
            "--verify-loops=10",
            "--verify-speed",
            "12.5",
            "--verify-pcm",
            "fixture.wav",
            "--verify-repeat",
            "3",
        ]
        .map(OsString::from),
    )
    .unwrap()
    .unwrap();
    assert_eq!(valid.verify_loops, NonZeroU64::new(10));
    assert_eq!(valid.verify_speed, Some(12.5));
    assert_eq!(valid.verify_repeat, NonZeroU64::new(3));
}

#[test]
fn ort_library_uses_cli_then_environment_then_executable_directory() {
    let fixtures = Fixture::new();
    let explicit = fixtures.file("override.dll");
    let environment = fixtures.file("environment.dll");
    let adjacent = fixtures.file("onnxruntime.dll");
    assert_eq!(
        resolve_ort_library(Some(&explicit), Some(&environment), || panic!()).unwrap(),
        explicit
    );
    assert_eq!(
        resolve_ort_library(None, Some(&environment), || panic!()).unwrap(),
        environment
    );
    assert_eq!(
        resolve_ort_library(None, None, || Ok(adjacent.clone())).unwrap(),
        adjacent
    );
    let missing = fixtures.0.join("missing.dll");
    assert_eq!(
        resolve_ort_library(Some(&missing), Some(&environment), || panic!()).unwrap(),
        missing
    );
}

#[cfg(windows)]
mod windows {
    use super::*;

    use std::io::BufRead;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::{Duration, Instant};

    use lc_asr_core::{AudioChunk, AudioChunks, AudioData, AudioSource, FileDecoder};
    use lc_backend::verification::FilePcm;
    use lc_capture::{CaptureState, RecordingReceiver};
    use lc_meetings::http_transport::WinHttpClient;
    use lc_service::models::ModelManager;
    use lc_service::{
        AppearanceSettings, AudioSourceState, CaptionSettings, Configuration, ConfigureModels,
        MeetingSettings, ModelInventory, ModelSettings, QueryApiModels, ServiceEvent, Snapshot,
        StartSession, StartedSession,
    };
    use serde_json::{Value, json};

    const PROBE_ROOT: &str = "LC_BACKEND_TEST_PROBE_FIXTURES";
    pub(super) const PROBE_DEVICE: &str = "LC_BACKEND_TEST_PROBE_DEVICE";
    pub(super) const PROBE_PCM: &str = "LC_BACKEND_TEST_PROBE_PCM";
    const PROBE_RETENTION: &str = "LC_BACKEND_TEST_PROBE_RETENTION";
    const PROBE_EVENT: &str = "LC_BACKEND_TEST_PROBE_EVENT";
    const PROBE_DRAFT_KEY: &str = "fixture-diagnostic-marker";
    pub(super) const TIMEOUT: Duration = Duration::from_secs(5);

    struct Probe {
        observer: Arc<EventObserver>,
        active: AtomicBool,
        root: PathBuf,
        device: Option<String>,
        verification: Option<FilePcm>,
        retain: bool,
        models: ModelManager,
        event_signal: Option<PathBuf>,
    }

    struct FixtureDecoder;

    impl FileDecoder for FixtureDecoder {
        fn chunks<'a>(&'a self, source: AudioSource<'a>, seconds: f64) -> AudioChunks<'a> {
            assert_eq!(seconds, 20.0);
            let AudioSource::Path(path) = source else {
                panic!("expected PCM fixture path")
            };
            assert_eq!(path.file_name().unwrap(), "输入.wav");
            assert!(path.is_file());
            Box::new(
                [[0.0, 0.25], [0.5, -1.0]]
                    .into_iter()
                    .enumerate()
                    .map(|(index, samples)| {
                        Ok(AudioChunk {
                            start: (index * 2) as f64 / 16000.0,
                            end: (index * 2 + 2) as f64 / 16000.0,
                            audio: AudioData::from_pcm16k(samples, None)?,
                            boundary: "fixture".into(),
                        })
                    }),
            )
        }
    }

    struct FixtureRecording(parking_lot::Mutex<std::fs::File>);

    impl RecordingReceiver for FixtureRecording {
        fn append_pcm(&self, bytes: &[u8]) -> io::Result<()> {
            self.0.lock().write_all(bytes)
        }

        fn finish(&self) -> io::Result<()> {
            self.0.lock().flush()
        }
    }

    impl ServiceFacade for Probe {
        fn configuration(&self) -> Result<Configuration> {
            Ok(MeetingSettings::default().configuration(
                &AppearanceSettings::default(),
                &CaptionSettings::default(),
                "fixtures/meetings".into(),
            ))
        }

        fn snapshot(&self) -> Result<Snapshot> {
            Ok(Snapshot {
                sequence: 0,
                session_id: None,
                state: "idle".into(),
                mode: "idle".into(),
                active: self.active.load(Ordering::SeqCst),
                audio_source: AudioSourceState {
                    source: "both".into(),
                    requested_source: None,
                    switching: false,
                },
                summary_busy: false,
                summary_state: String::new(),
                meeting: None,
                captions: Vec::new(),
                pending: None,
                translation_units: Vec::new(),
                translations: Vec::new(),
                translation_state: String::new(),
            })
        }

        fn set_appearance(&self, mode: &str) -> Result<()> {
            (self.observer)(ServiceEvent {
                sequence: 1,
                session_id: None,
                name: "appearance".into(),
                payload: json!(mode),
            });
            Ok(())
        }

        fn configure_models(&self, request: ConfigureModels) -> Result<ModelInventory> {
            assert_eq!(request.selected_model, "qwen-0.6b");
            let settings = ModelSettings::from_request(request, &self.models.settings().device);
            let device = settings.device.clone();
            self.models.configure(settings)?;
            (self.observer)(ServiceEvent {
                sequence: 1,
                session_id: None,
                name: "models.configured".into(),
                payload: json!({"device":device}),
            });
            Ok(self.models.inventory(Some(&device)))
        }

        fn model_inventory(&self) -> Result<ModelInventory> {
            Ok(self.models.inventory(self.device.as_deref()))
        }

        fn api_models(&self, request: QueryApiModels) -> Result<Vec<String>> {
            Err(ServiceError::request_failed(format!(
                "查询失败 {}",
                request.api_key
            )))
        }

        fn start(&self, _request: StartSession) -> Result<StartedSession> {
            if let Some(pcm) = &self.verification {
                let recording = self.retain.then(|| {
                    let file =
                        std::fs::File::create(self.root.join("recording-fixture.pcm")).unwrap();
                    Arc::new(FixtureRecording(parking_lot::Mutex::new(file)))
                        as Arc<dyn RecordingReceiver>
                });
                let capture = pcm.capture(recording.clone());
                capture.start()?;
                // Retrying start must not duplicate an already-written recording.
                capture.start()?;
                assert_eq!(capture.status().state, CaptureState::Stopped);
                assert_eq!(capture.status().duration_seconds, 4.0 / 16000.0);
                let chunk = capture.window(0.5 / 16000.0, 2.5 / 16000.0)?;
                assert_eq!(chunk.samples(), &[0.0, 0.25]);
                let chunk = capture.window(-2.0 / 16000.0, 4.0 / 16000.0)?;
                assert_eq!(chunk.samples(), &[0.5, -1.0]);
                capture.stop()?;
                if let Some(recording) = recording {
                    recording.finish().unwrap();
                }
                (self.observer)(ServiceEvent {
                    sequence: 1,
                    session_id: Some("fixture-session".into()),
                    name: "finished".into(),
                    payload: Value::Null,
                });
            } else {
                self.active.store(true, Ordering::SeqCst);
                if let Some(signal) = self.event_signal.clone() {
                    let observer = self.observer.clone();
                    thread::spawn(move || {
                        let deadline = Instant::now() + TIMEOUT;
                        while Instant::now() < deadline {
                            if signal.is_file() {
                                observer(ServiceEvent {
                                    sequence: 1,
                                    session_id: Some("fixture-session".into()),
                                    name: "progress".into(),
                                    payload: json!({"stage":"runtime_setup","state":"completed","seconds":0.0}),
                                });
                                return;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                    });
                }
            }
            Ok(StartedSession {
                session_id: "fixture-session".into(),
            })
        }

        fn stop(&self, cancel: bool) -> Result<()> {
            if self.active.swap(false, Ordering::SeqCst) && !cancel {
                eprintln!("capture-stopped");
            }
            Ok(())
        }

        fn close(&self) -> Result<()> {
            if self.active.load(Ordering::SeqCst) {
                return Err(ServiceError::request_failed("fixture capture not stopped"));
            }
            Ok(())
        }

        fn redact(&self, message: &str) -> String {
            message.into()
        }
    }

    #[test]
    fn process_probe() {
        let Some(root) = env::var_os(PROBE_ROOT) else {
            return;
        };
        harden_process();
        // Libtest writes its banner before entering this function. Use its second
        // inherited pipe for protocol output so the banner stays off that pipe.
        stdio::swap_test_pipes().unwrap();
        let library = PathBuf::from(&root).join("fixture.dll");
        let mut args = vec![
            OsString::from("--root"),
            root,
            OsString::from("--ort-library"),
            library.into_os_string(),
        ];
        if let Some(device) = env::var_os(PROBE_DEVICE) {
            args.extend([OsString::from("--device"), device]);
        }
        if let Some(pcm) = env::var_os(PROBE_PCM) {
            args.extend([OsString::from("--verify-pcm"), pcm]);
        }
        if env::var_os(super::desktop::REPLAY_PROBE).is_some() {
            args.extend(
                ["--verify-speed=4", "--verify-loops=4", "--verify-repeat=3"].map(OsString::from),
            );
        }
        let code = run(args, |options, observer| {
            if env::var_os(super::desktop::DESKTOP_PROBE).is_some() {
                return super::desktop::service(options, observer);
            }
            stdio::write_test_markers().unwrap();
            println!("rust-stdout");
            let verification = options
                .verify_pcm
                .as_deref()
                .map(|source| FilePcm::decode(source, &FixtureDecoder))
                .transpose()?;
            let models = ModelManager::new(
                options.root.clone(),
                options.ort_library.expect("resolved ORT path"),
                Arc::new(WinHttpClient),
                |_| {},
            )?;
            Ok(Arc::new(Probe {
                observer,
                active: AtomicBool::new(false),
                root: options.root,
                device: options.device,
                verification,
                retain: env::var_os(PROBE_RETENTION).is_some(),
                event_signal: env::var_os(PROBE_EVENT).map(PathBuf::from),
                models,
            }))
        });
        std::process::exit(if code == ExitCode::SUCCESS { 0 } else { 1 });
    }

    pub(super) struct ProbeChild(Option<Child>);

    impl ProbeChild {
        fn start(fixture: &Fixture) -> Self {
            Self::start_with(fixture, |_| {})
        }

        pub(super) fn start_with(fixture: &Fixture, configure: impl FnOnce(&mut Command)) -> Self {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args(["--exact", "tests::windows::process_probe", "--nocapture"])
                .env(PROBE_ROOT, &fixture.0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
            configure(&mut command);
            Self(Some(command.spawn().unwrap()))
        }

        pub(super) fn child(&mut self) -> &mut Child {
            self.0.as_mut().unwrap()
        }

        pub(super) fn output(mut self) -> Output {
            let deadline = Instant::now() + TIMEOUT;
            while self.child().try_wait().unwrap().is_none() {
                assert!(Instant::now() < deadline, "backend child did not exit");
                thread::sleep(Duration::from_millis(10));
            }
            self.0.take().unwrap().wait_with_output().unwrap()
        }
    }

    impl Drop for ProbeChild {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[test]
    fn test_real_child_utf8_handshake_unknown_request_and_shutdown() {
        let fixtures = Fixture::new();
        let mut process = ProbeChild::start(&fixtures);
        process
            .child()
            .stdin
            .as_mut()
            .unwrap()
            .write_all(
                concat!(
                    "{\"id\":1,\"method\":\"hello\"}\n",
                    "{\"id\":2,\"method\":\"appearance.set\",\"params\":{\"mode\":\"dark\"}}\n",
                    "{\"id\":3,\"method\":\"unknown\"}\n",
                    "{\"id\":4,\"method\":\"shutdown\"}\n",
                )
                .as_bytes(),
            )
            .unwrap();
        let output = process.output();
        assert!(output.status.success());
        let diagnostics = String::from_utf8(output.stdout).unwrap();
        let protocol = String::from_utf8(output.stderr).unwrap();
        for marker in ["native-fd-1", "native-std-output-handle", "rust-stdout"] {
            assert!(
                diagnostics.lines().any(|line| line == marker),
                "missing diagnostic marker"
            );
            assert!(!protocol.contains(marker));
        }
        assert_eq!(
            protocol
                .as_bytes()
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count(),
            5
        );
        assert!(!protocol.as_bytes().contains(&b'\r'));
        let rows: Vec<Value> = protocol
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows[0]["result"]["protocol"], 1);
        assert_eq!(rows[1]["name"], "appearance");
        assert_eq!(rows[1]["payload"], "dark");
        assert_eq!(rows[3]["error"]["message"], "不支持的接口方法");
        assert_eq!(rows[4]["result"]["closed"], true);
    }

    #[test]
    fn broken_child_output_stops_capture_with_stdin_open() {
        let fixtures = Fixture::new();
        let signal = fixtures.0.join("emit-progress");
        let mut process = ProbeChild::start_with(&fixtures, |command| {
            command.env(PROBE_EVENT, &signal);
        });
        let (send, received) = crossbeam_channel::bounded(1);
        let (close, closing) = crossbeam_channel::bounded(1);
        let protocol = process.child().stderr.take().unwrap();
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(protocol);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            send.send(line).unwrap();
            closing.recv_timeout(TIMEOUT).unwrap();
        });
        let mut input = process.child().stdin.take().unwrap();
        input
            .write_all(b"{\"id\":1,\"method\":\"session.start\"}\n")
            .unwrap();
        let line = received.recv_timeout(TIMEOUT).unwrap();
        let row: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(row["result"]["session_id"], "fixture-session");
        close.send(()).unwrap();
        reader.join().unwrap();
        std::fs::write(signal, b"ready").unwrap();
        let result = process.output();
        drop(input);
        assert!(result.status.success());
        let logs = String::from_utf8(result.stdout).unwrap();
        assert!(logs.contains("capture-stopped"));
        let (_, log) = logs
            .split_once(" ERROR livecaptions_backend.__main__: ")
            .unwrap();
        assert!(log.starts_with("Protocol output closed; stopping capture"));
    }
    #[test]
    fn test_saved_device_survives_real_process_restart_and_cli_override() {
        let fixtures = Fixture::new();
        for (configure, override_device, expected) in [
            (true, None, "cpu"),
            (false, None, "cpu"),
            (false, Some("Vulkan1"), "Vulkan1"),
            (false, None, "cpu"),
        ] {
            let mut process = ProbeChild::start_with(&fixtures, |command| {
                if let Some(device) = override_device {
                    command.env(PROBE_DEVICE, device);
                }
            });
            let first = if configure {
                json!({"id":1,"method":"models.configure","params":{"selected_model":"qwen-0.6b","device":"cpu"}})
            } else {
                json!({"id":1,"method":"models.list"})
            };
            write!(
                process.child().stdin.as_mut().unwrap(),
                "{first}\n{{\"id\":2,\"method\":\"shutdown\"}}\n"
            )
            .unwrap();
            let output = process.output();
            assert!(output.status.success());
            let protocol = String::from_utf8(output.stderr).unwrap();
            let rows: Vec<Value> = protocol
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let response = rows.iter().find(|row| row["id"] == 1).unwrap();
            assert_eq!(response["result"]["settings"]["device"], expected);
            if configure {
                assert!(rows.iter().any(|row| row["name"] == "models.configured"));
            }
            let persisted =
                ModelSettings::load(&fixtures.0.join("data/model-settings.json")).unwrap();
            assert_eq!(persisted.device, "cpu");
        }
    }

    #[test]
    fn child_diagnostics_do_not_expose_draft_credentials() {
        let fixtures = Fixture::new();
        let mut process = ProbeChild::start(&fixtures);
        let request = json!({
            "id": 1,
            "method": "profiles.models",
            "params": {"base_url":"http://localhost", "api_key":PROBE_DRAFT_KEY}
        });
        let mut input = process.child().stdin.take().unwrap();
        writeln!(input, "{request}").unwrap();
        drop(input);

        let output = process.output();
        assert!(output.status.success());
        let diagnostics = String::from_utf8(output.stdout).unwrap();
        let protocol = String::from_utf8(output.stderr).unwrap();
        assert!(diagnostics.contains("native-fd-1"));
        assert!(!diagnostics.contains(PROBE_DRAFT_KEY));
        assert!(!protocol.contains(PROBE_DRAFT_KEY));
        let row: Value = serde_json::from_str(&protocol).unwrap();
        assert_eq!(row["error"]["message"], "查询失败 [redacted]");
    }

    #[test]
    fn verify_pcm_runs_silently_with_optional_recording() {
        for retain in [false, true] {
            let fixtures = Fixture::new();
            let pcm = fixtures.file("输入.wav");
            let mut process = ProbeChild::start_with(&fixtures, |command| {
                command.env(PROBE_PCM, pcm);
                if retain {
                    command.env(PROBE_RETENTION, "1");
                }
            });
            process
                .child()
                .stdin
                .as_mut()
                .unwrap()
                .write_all(
                    concat!(
                        "{\"id\":1,\"method\":\"session.start\"}\n",
                        "{\"id\":2,\"method\":\"shutdown\"}\n",
                    )
                    .as_bytes(),
                )
                .unwrap();
            let output = process.output();
            assert!(output.status.success());
            let protocol = String::from_utf8(output.stderr).unwrap();
            let rows: Vec<Value> = protocol
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0]["name"], "finished");
            assert_eq!(rows[1]["result"]["session_id"], "fixture-session");
            assert_eq!(rows[2]["result"]["closed"], true);
            let recording = fixtures.0.join("recording-fixture.pcm");
            if retain {
                let expected: Vec<_> = [0_i16, 8191, 16383, -32767]
                    .into_iter()
                    .flat_map(i16::to_le_bytes)
                    .collect();
                assert_eq!(std::fs::read(recording).unwrap(), expected);
            } else {
                assert!(!recording.exists());
            }
        }
    }
}
