#[path = "common/device.rs"]
mod device;
#[path = "common/segmenter.rs"]
mod segmenter;
#[path = "common/temp.rs"]
mod temp;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use device::{FakeHost, WAIT, Writer};
use lc_asr_core::{
    AsrError, AudioData, EventStream, LiveRecognizer, Result, SAMPLE_RATE, Segment, Serializable,
    StartupObserver, StreamEvent, StreamEventKind, WindowSegmenter,
};
use lc_capture::{
    AudioSink, CallbackControl, Capture, CaptureState, CaptureStatus, ClosableCapture, DeviceKind,
    PcmSpool, RecordingBacklog, RecordingOptions, SessionCallbacks, SessionRunner, StopSignal,
};
use lc_pycompat::{JsonOptions, json_dumps, round_half_even_i64};
use parking_lot::Mutex;
use segmenter::FakeSegmenter;
use serde_json::{Value, json};
use temp::TempDir;

#[derive(Default)]
struct Trace {
    rows: Vec<Value>,
    pcm: Vec<f32>,
}

impl Trace {
    fn lifecycle(&mut self, action: &str) {
        self.rows
            .push(json!({"kind": "lifecycle", "action": action}));
    }

    fn save(&self, output: &Path, name: &str, mode: &str) {
        static RUST_VERSION: OnceLock<String> = OnceLock::new();
        let version = RUST_VERSION.get_or_init(|| {
            let result = std::process::Command::new("rustc")
                .arg("--version")
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        });
        let meta = json!({
            "kind": "meta", "case": name, "mode": mode, "language": "auto", "input": "live/cases.json",
            "device": "scripted", "threads": 1, "sample_rate": SAMPLE_RATE, "input_samples": self.pcm.len(),
            "appended_silence_samples": 0, "packet_samples": null, "rust_version": version,
            "numpy_version": null, "onnxruntime_version": null, "crispasr_version": null
        });
        let end = json!({"kind": "end", "ok": true});
        let mut jsonl = String::new();
        for row in std::iter::once(&meta)
            .chain(&self.rows)
            .chain(std::iter::once(&end))
        {
            let options = JsonOptions {
                ensure_ascii: false,
                allow_nan: false,
                ..Default::default()
            };
            jsonl.push_str(&json_dumps(row, options).unwrap());
            jsonl.push('\n');
        }
        fs::create_dir_all(output).unwrap();
        fs::write(output.join(format!("{name}.jsonl")), jsonl).unwrap();
        let pcm: Vec<_> = self
            .pcm
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        fs::write(output.join(format!("{name}.f32")), pcm).unwrap();
        fs::write(
            output.join(format!("{name}.json")),
            json!({"dtype": "f32", "shape": [self.pcm.len()]}).to_string(),
        )
        .unwrap();
    }

    fn assert_reference(&self, root: &Path, name: &str) {
        let expected =
            fs::read_to_string(root.join("python").join(format!("{name}.jsonl"))).unwrap();
        let actual = fs::read_to_string(root.join("rust").join(format!("{name}.jsonl"))).unwrap();
        let rows = |data: &str| {
            data.lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        let expected = rows(&expected);
        let actual = rows(&actual);
        assert_eq!(actual.len(), expected.len(), "{name}: trace length");
        for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate().skip(1) {
            assert_eq!(actual, expected, "{name} record {}", index + 1);
        }
        let reference = fs::read(root.join("python").join(format!("{name}.f32"))).unwrap();
        assert_eq!(reference.len(), self.pcm.len() * 4, "{name}: PCM length");
        let mut mismatches = 0;
        let mut max_diff = 0.0_f64;
        for (&actual, expected) in self.pcm.iter().zip(reference.as_chunks::<4>().0) {
            let expected = f32::from_le_bytes(*expected);
            if actual.to_bits() != expected.to_bits() {
                mismatches += 1;
                max_diff = max_diff.max((f64::from(actual) - f64::from(expected)).abs());
            }
        }
        println!(
            "{name}: {} records, {} f32 samples, {mismatches} differences, max abs {max_diff:e}",
            actual.len(),
            self.pcm.len()
        );
        assert_eq!(
            mismatches, 0,
            "{name}: f32 mismatches, max abs {max_diff:e}"
        );
    }
}

fn oracle() -> PathBuf {
    let root = PathBuf::from(
        std::env::var_os("LC_ORACLE_DIR").expect("set LC_ORACLE_DIR to work/rust/oracle"),
    );
    if root.join("python").is_dir() {
        root
    } else {
        root.join("live")
    }
}

fn cases() -> Value {
    serde_json::from_str(include_str!("../../../tools/oracle/live/cases.json")).unwrap()
}

struct SessionCapture {
    case: Value,
    trace: Arc<Mutex<Trace>>,
    stop: Arc<StopSignal>,
    cancel: Arc<StopSignal>,
    spool: PcmSpool,
    poll: AtomicUsize,
    stopped: AtomicBool,
}

impl Capture for SessionCapture {
    fn start(&self) -> Result<()> {
        self.trace.lock().lifecycle("capture.start");
        if self.case["window"] == "spool" {
            let duration = self.case["polls"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .as_f64()
                .unwrap();
            let length = round_half_even_i64(duration * f64::from(SAMPLE_RATE)) as usize;
            self.spool.append(&vec![0.1; length]).unwrap();
        }
        Ok(())
    }

    fn heartbeat(&self) {
        let poll = self.poll.fetch_add(1, Ordering::Relaxed) + 1;
        assert!(
            poll <= self.case["polls"].as_array().unwrap().len(),
            "polls exhausted"
        );
        if self.case["stop_at"].as_u64() == Some(poll as u64) {
            self.stop.set();
        }
        if self.case["cancel_at"].as_u64() == Some(poll as u64) {
            self.cancel.set();
        }
    }

    fn status(&self) -> CaptureStatus {
        let poll = self.poll.load(Ordering::Relaxed);
        let stopped = self.stopped.load(Ordering::Acquire)
            || self.case["stopped_at"]
                .as_u64()
                .is_some_and(|at| poll as u64 >= at);
        let duration = self.case["polls"][poll - 1].as_f64().unwrap();
        let mut status = CaptureStatus::new(
            if stopped {
                CaptureState::Stopped
            } else {
                CaptureState::Recording
            },
            duration,
        );
        status.buffer_seconds = self.case["buffer"].as_f64();
        status
    }

    fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        let status = self.status();
        let path = if status
            .buffer_seconds
            .is_some_and(|buffer| start < status.duration_seconds - buffer + 0.1)
        {
            self.case["window"].as_str().unwrap()
        } else {
            "memory"
        };
        self.trace
            .lock()
            .rows
            .push(json!({"kind": "read", "start": start, "end": end, "path": path}));
        match path {
            "backlog" => Err(AsrError::new(
                "capture_backlog",
                "识别落后超出音频缓冲，这段音频已无法转写。",
            )),
            "spool" => AudioData::from_pcm16k(self.spool.samples(start, end)?, None),
            _ => {
                let length = round_half_even_i64((end - start) * f64::from(SAMPLE_RATE)) as usize;
                AudioData::from_pcm16k(vec![0.1; length], None)
            }
        }
    }

    fn stop(&self) -> Result<()> {
        self.trace.lock().lifecycle("capture.stop");
        self.stopped.store(true, Ordering::Release);
        Ok(())
    }

    fn as_closable(&self) -> Option<&dyn ClosableCapture> {
        Some(self)
    }
}

impl ClosableCapture for SessionCapture {
    fn close(&self) -> Result<()> {
        self.trace.lock().lifecycle("capture.close");
        self.spool.close();
        Ok(())
    }
}

struct RangeRecognizer(Arc<Mutex<Trace>>);

impl LiveRecognizer for RangeRecognizer {
    fn prepare(&self, _: Option<&StartupObserver<'_>>) -> Result<()> {
        Ok(())
    }

    fn create_stream(
        &self,
        _: Option<&str>,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>> {
        Ok(Box::new(RangeStream {
            trace: self.0.clone(),
            segmenter,
            closed: false,
            calls: 0,
        }))
    }
}

struct RangeStream {
    trace: Arc<Mutex<Trace>>,
    segmenter: Box<dyn WindowSegmenter>,
    closed: bool,
    calls: u64,
}

fn seconds(samples: usize) -> f64 {
    samples as f64 / f64::from(SAMPLE_RATE)
}

impl EventStream for RangeStream {
    fn feed(&mut self, samples: &[f32], emit_partial: bool) -> Result<Vec<StreamEvent>> {
        let mut trace = self.trace.lock();
        let start = trace.pcm.len();
        trace.pcm.extend_from_slice(samples);
        let end = trace.pcm.len();
        self.calls += 1;
        trace.rows.push(json!({
            "kind": "feed", "cursor": seconds(start), "end": seconds(end),
            "emit_partial": emit_partial, "silent": samples.iter().all(|sample| *sample == 0.0)
        }));
        if !emit_partial {
            return Ok(Vec::new());
        }
        let mut segment = Segment::new(
            self.calls,
            seconds(start),
            seconds(end),
            format!("{start}:{end}"),
        );
        segment.final_ = false;
        segment.boundary = "partial".into();
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Partial,
            segment: Some(segment),
            sentence: None,
        }])
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        self.closed = true;
        self.segmenter.close()?;
        let mut trace = self.trace.lock();
        trace.lifecycle("stream.finish");
        let end = trace.pcm.len();
        let segment = Segment::new(self.calls + 1, 0.0, seconds(end), format!("0:{end}"));
        Ok(vec![StreamEvent {
            kind: StreamEventKind::Final,
            segment: Some(segment),
            sentence: None,
        }])
    }

    fn cancel(&mut self) -> Result<()> {
        self.closed = true;
        self.trace.lock().lifecycle("stream.cancel");
        self.segmenter.close()
    }

    fn closed(&self) -> bool {
        self.closed
    }
}

#[test]
#[ignore = "requires the Python M6 output in LC_ORACLE_DIR"]
fn m6a_scripted_session_runner() {
    let root = oracle();
    for case in cases()["sessions"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let trace = Arc::new(Mutex::new(Trace::default()));
        let stop = Arc::new(StopSignal::default());
        let cancel = Arc::new(StopSignal::default());
        let dir = TempDir::new();
        let capture = Arc::new(SessionCapture {
            case: case.clone(),
            trace: trace.clone(),
            stop: stop.clone(),
            cancel: cancel.clone(),
            spool: PcmSpool::new(Some(dir.path().into())),
            poll: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
        });
        let runner = SessionRunner::new(
            Arc::new(RangeRecognizer(trace.clone())),
            || Ok(Box::new(FakeSegmenter::default())),
            move || Ok(capture.clone()),
        );
        let mut events = |batch: Vec<StreamEvent>| {
            for event in batch {
                let mut row = event.segment.unwrap().to_dict();
                let fields = row.as_object_mut().unwrap();
                fields.shift_remove("inference_seconds");
                fields.insert("kind".into(), "event".into());
                fields.insert("event".into(), json!(event.kind));
                trace.lock().rows.push(row);
            }
        };
        let mut state = |state: lc_capture::SessionState| {
            trace
                .lock()
                .rows
                .push(json!({"kind": "state", "state": state.as_str()}));
        };
        let mut warning = |message: &str| {
            trace
                .lock()
                .rows
                .push(json!({"kind": "warning", "message": message}));
        };
        let mut callbacks = SessionCallbacks::new(&mut events, &mut state);
        callbacks.on_warning = Some(&mut warning);
        runner
            .run("auto", &stop, cancel.as_ref(), callbacks)
            .unwrap();
        let trace = trace.lock();
        assert!(!trace.pcm.is_empty());
        assert!(trace.rows.iter().any(|row| row["kind"] == "event"));
        trace.save(&root.join("rust"), name, "M6a");
        trace.assert_reference(&root, name);
    }
}

fn as_kind(value: &Value) -> DeviceKind {
    match value.as_str().unwrap() {
        "microphone" => DeviceKind::Microphone,
        "system" => DeviceKind::System,
        value => panic!("unknown device kind {value}"),
    }
}

fn seeded_pcm(mut seed: u32, len: usize) -> Vec<f32> {
    (0..len)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (((seed >> 8) & 0xffff) as i32 - 32768) as f32 / 65536.0
        })
        .collect()
}

fn status_row(status: CaptureStatus) -> Value {
    json!({
        "kind": "status", "state": status.state.as_str(), "source": status.source,
        "duration_seconds": status.duration_seconds, "limit_seconds": status.limit_seconds,
        "buffer_seconds": status.buffer_seconds, "buffered_blocks": status.buffered_blocks,
        "saved_audio": status.saved_audio,
    })
}

#[test]
#[ignore = "requires the Python M6 output in LC_ORACLE_DIR"]
fn m6b_scripted_recording() {
    let cases = cases();
    let case = &cases["recording"];
    let name = case["name"].as_str().unwrap();
    let root = oracle();
    let out = root.join("rust");
    let dir = TempDir::new();
    let spool = Arc::new(PcmSpool::new(Some(dir.path().into())));
    let writer = Arc::new(Writer::default());
    let tee = Arc::new(RecordingBacklog::new(spool.clone(), writer.clone()));
    let host = FakeHost::new(
        case["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                device::device(
                    as_kind(&item["kind"]),
                    item["sample_rate"].as_u64().unwrap() as u32,
                    item["channels"].as_u64().unwrap() as u16,
                )
            })
            .collect(),
    );
    let origin = case["origin"].as_f64().unwrap();
    host.time(origin);
    let capture = host.recording(
        case["source"].as_str().unwrap(),
        RecordingOptions {
            backlog: Some(tee),
            ..RecordingOptions::default()
        },
    );
    capture.start().unwrap();
    let mut trace = Trace::default();
    host.time(origin + case["first_status_time"].as_f64().unwrap());
    trace.rows.push(status_row(capture.status()));
    for step in case["steps"].as_array().unwrap() {
        host.time(origin + step["time"].as_f64().unwrap());
        if !step["track"].is_null() {
            let stream = host.latest(as_kind(&step["track"]));
            let channels = step["channels"].as_u64().unwrap() as u16;
            assert_eq!(
                (u64::from(stream.rate), stream.channels),
                (step["sample_rate"].as_u64().unwrap(), channels)
            );
            let pcm = seeded_pcm(
                step["seed"].as_u64().unwrap() as u32,
                step["frames"].as_u64().unwrap() as usize * usize::from(channels),
            );
            assert_eq!(
                stream.pcm(&pcm, step["flags"].as_u64().unwrap() as u32),
                CallbackControl::Continue
            );
        } else if let Some(source) = step["source"].as_str() {
            let source = capture
                .set_source(source)
                .unwrap()
                .wait_timeout(WAIT)
                .unwrap()
                .unwrap();
            trace.rows.push(json!({"kind": "source", "source": source}));
        } else {
            assert_eq!(step["stop"], true);
            capture.stop().unwrap();
        }
        trace.rows.push(status_row(capture.status()));
    }
    assert_eq!(capture.status().state, CaptureState::Stopped);
    for window in case["windows"].as_array().unwrap() {
        let start = window[0].as_f64().unwrap();
        let end = window[1].as_f64().unwrap();
        let audio = capture.window(start, end).unwrap();
        trace.rows.push(json!({"kind": "recording_window", "start": start, "end": end, "samples": audio.samples().len()}));
        trace.pcm.extend_from_slice(audio.samples());
    }
    for message in capture.warnings() {
        trace
            .rows
            .push(json!({"kind": "warning", "message": message}));
    }
    assert_eq!(*writer.finishes.lock(), 1);
    assert_eq!(spool.duration(), seconds(writer.bytes.lock().len() / 2));
    let mut files = dir.path().read_dir().unwrap();
    let spool_bytes = fs::read(files.next().unwrap().unwrap().path()).unwrap();
    assert!(files.next().is_none());
    assert_eq!(spool_bytes, *writer.bytes.lock());
    trace.save(&out, name, "M6b");
    for (suffix, bytes) in [
        ("spool", &spool_bytes),
        ("recording", &*writer.bytes.lock()),
    ] {
        let filename = format!("{name}.{suffix}.i16");
        fs::write(out.join(&filename), bytes).unwrap();
        fs::write(
            out.join(format!("{name}.{suffix}.json")),
            json!({"dtype": "i16", "shape": [bytes.len() / 2]}).to_string(),
        )
        .unwrap();
        let expected = fs::read(root.join("python").join(&filename)).unwrap();
        assert_eq!(bytes.len(), expected.len());
        let first = bytes
            .iter()
            .zip(expected)
            .position(|(actual, expected)| *actual != expected);
        assert_eq!(first, None, "{suffix}: first differing byte");
        println!("{name}.{suffix}: {} bytes match", bytes.len());
    }
    capture.close().unwrap();
    assert_eq!(*writer.finishes.lock(), 2);
    assert!(dir.path().read_dir().unwrap().next().is_none());
    trace.assert_reference(&root, name);
}
