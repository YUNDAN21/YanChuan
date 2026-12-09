mod common;

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{Engine, recognizer};
use lc_asr_core::{EndpointDetector, Result, SpeechDetector, Window, WindowSegmenter};
use lc_asr_segment::{EndpointOptions, ModelSegmenter};
use serde_json::{Value, from_str};

const VAD_FRAME: usize = 512;
const PACKET_SAMPLES: usize = 1600;

#[derive(Debug, Clone, Copy)]
struct Probe {
    frame: usize,
    start: usize,
    samples: usize,
    probability: f64,
}

#[derive(Debug, PartialEq, Eq)]
struct RecordedWindow {
    segment: u64,
    start_bits: u64,
    end_bits: u64,
    final_: bool,
    boundary: String,
    emit_partial: bool,
}

impl RecordedWindow {
    fn from_window(window: &Window, emit_partial: bool) -> Self {
        Self {
            segment: window.segment_id,
            start_bits: window.start.to_bits(),
            end_bits: window.end.to_bits(),
            final_: window.final_,
            boundary: window.boundary.clone(),
            emit_partial,
        }
    }
}

struct Replay {
    pcm: Arc<[f32]>,
    vad: Vec<f64>,
    endpoint: Vec<Probe>,
    windows: Vec<RecordedWindow>,
    emit_partial: bool,
    language: String,
}

impl Replay {
    fn read(root: &Path, case: &str, mode: &str, language: &str) -> Self {
        let path = root
            .join("runs/cpu")
            .join(format!("{case}__{mode}__{language}.jsonl"));
        let data =
            fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        let mut rows = data
            .lines()
            .map(|text| from_str::<Value>(text).expect("valid oracle JSONL record"));
        let meta = rows.next().unwrap();
        assert_eq!(meta["kind"].as_str(), Some("meta"));
        assert_eq!(meta["case"].as_str(), Some(case));
        assert_eq!(meta["mode"].as_str(), Some(mode));
        assert_eq!(meta["language"].as_str(), Some(language));
        assert_eq!(meta["device"].as_str(), Some("cpu"));
        assert_eq!(meta["packet_samples"].as_u64(), Some(PACKET_SAMPLES as u64));
        let path = root
            .join("decode")
            .join(format!("{}.f32", meta["input"].as_str().unwrap()));
        let raw = fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        let count = meta["input_samples"].as_u64().unwrap() as usize;
        assert_eq!(raw.len(), count * size_of::<f32>());
        let mut pcm = raw
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect::<Vec<_>>();
        let silence = meta["appended_silence_samples"].as_u64().unwrap() as usize;
        pcm.resize(count + silence, 0.0);
        let mut replay = Self {
            pcm: pcm.into(),
            vad: Vec::new(),
            endpoint: Vec::new(),
            windows: Vec::new(),
            emit_partial: mode == "M1",
            language: language.into(),
        };
        let mut successful = false;
        for row in rows {
            assert!(!successful, "records after the end marker");
            match row["kind"].as_str().unwrap() {
                "vad" => {
                    assert_eq!(row["frame"].as_u64(), Some(replay.vad.len() as u64));
                    replay.vad.push(row["p"].as_f64().unwrap());
                }
                "endpoint" => {
                    assert_eq!(row["probe"].as_u64(), Some(replay.endpoint.len() as u64));
                    replay.endpoint.push(Probe {
                        frame: row["frame"].as_u64().unwrap() as usize,
                        start: row["context_start"].as_u64().unwrap() as usize,
                        samples: row["context_samples"].as_u64().unwrap() as usize,
                        probability: row["p"].as_f64().unwrap(),
                    });
                }
                "window" => replay.windows.push(RecordedWindow {
                    segment: row["segment_id"].as_u64().unwrap(),
                    start_bits: row["start"].as_f64().unwrap().to_bits(),
                    end_bits: row["end"].as_f64().unwrap().to_bits(),
                    final_: row["final"].as_bool().unwrap(),
                    boundary: row["boundary"].as_str().unwrap().into(),
                    emit_partial: row["emit_partial"].as_bool().unwrap(),
                }),
                "end" => {
                    assert_eq!(
                        row["ok"].as_bool(),
                        Some(true),
                        "{case}/{mode}/{language}: {row}"
                    );
                    successful = true;
                }
                "asr" | "event" => {}
                kind => panic!("unexpected record {kind}"),
            }
        }
        assert!(successful);
        assert_eq!(replay.vad.len(), replay.pcm.len() / VAD_FRAME);
        assert!(!replay.windows.is_empty());
        replay
    }

    fn check(&self, packet_length: usize) {
        let frames = Arc::new(AtomicUsize::new(0));
        let resets = Arc::new(AtomicUsize::new(0));
        let speech = PlaybackSpeech {
            frames: frames.clone(),
            resets: resets.clone(),
            probabilities: self.vad.clone(),
        };
        let endpoint = Arc::new(PlaybackEndpoint {
            frames: frames.clone(),
            pcm: self.pcm.clone(),
            probes: Mutex::new(self.endpoint.iter().copied().collect()),
        });
        let model = ModelSegmenter::new(
            Box::new(speech),
            endpoint.clone(),
            EndpointOptions::default(),
        )
        .unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let trace = CapturedSegmenter {
            model,
            windows: captured.clone(),
            emit_partial: self.emit_partial,
        };
        let api = recognizer(Arc::new(Engine {
            keep_audio: false,
            ..Engine::default()
        }));
        let mut stream = api
            .create_stream(Some(&self.language), "", None, Some(Box::new(trace)), None)
            .unwrap();
        for packet in self.pcm.chunks(packet_length) {
            stream.feed(packet, self.emit_partial).unwrap();
        }
        stream.finish().unwrap();
        assert!(stream.closed());
        assert_eq!(stream.buffered_seconds(), 0.0);
        assert_eq!(frames.load(Ordering::Relaxed), self.vad.len());
        assert_eq!(resets.load(Ordering::Relaxed), 1);
        assert!(endpoint.probes.lock().unwrap().is_empty());
        let captured = captured.lock().unwrap();
        assert_eq!(captured.len(), self.windows.len());
        for (index, (actual, expected)) in captured.iter().zip(&self.windows).enumerate() {
            assert_eq!(
                actual, expected,
                "window {index}, packet length {packet_length}"
            );
        }
    }
}

struct PlaybackSpeech {
    frames: Arc<AtomicUsize>,
    resets: Arc<AtomicUsize>,
    probabilities: Vec<f64>,
}

impl SpeechDetector for PlaybackSpeech {
    fn frame_samples(&self) -> usize {
        VAD_FRAME
    }
    fn probability(&mut self, pcm: &[f32]) -> Result<f64> {
        assert_eq!(pcm.len(), VAD_FRAME);
        let index = self.frames.fetch_add(1, Ordering::Relaxed);
        Ok(self.probabilities[index])
    }
    fn reset(&mut self) {
        self.resets.fetch_add(1, Ordering::Relaxed);
    }
}

struct PlaybackEndpoint {
    frames: Arc<AtomicUsize>,
    pcm: Arc<[f32]>,
    probes: Mutex<VecDeque<Probe>>,
}

impl EndpointDetector for PlaybackEndpoint {
    fn context_samples(&self) -> usize {
        128000
    }
    fn probability(&self, pcm: &[f32]) -> Result<f64> {
        let expected = self
            .probes
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected endpoint probe");
        let frames = self.frames.load(Ordering::Relaxed);
        assert_eq!(frames - 1, expected.frame);
        assert_eq!(pcm.len(), expected.samples);
        assert_eq!(frames * VAD_FRAME - pcm.len(), expected.start);
        let original = &self.pcm[expected.start..expected.start + expected.samples];
        assert!(
            pcm.iter()
                .zip(original)
                .all(|(actual, original)| actual.to_bits() == original.to_bits())
        );
        Ok(expected.probability)
    }
}

struct CapturedSegmenter {
    model: ModelSegmenter,
    windows: Arc<Mutex<Vec<RecordedWindow>>>,
    emit_partial: bool,
}

impl CapturedSegmenter {
    fn record<'a>(&self, windows: impl IntoIterator<Item = &'a Window>, emit_partial: bool) {
        self.windows.lock().unwrap().extend(
            windows
                .into_iter()
                .map(|window| RecordedWindow::from_window(window, emit_partial)),
        );
    }
}

impl WindowSegmenter for CapturedSegmenter {
    fn start(&self) -> Option<f64> {
        self.model.start()
    }
    fn feed(&mut self, pcm: &[f32], offset: f64) -> Result<Vec<Window>> {
        let windows = self.model.feed(pcm, offset)?;
        self.record(&windows, self.emit_partial && pcm.len() == PACKET_SAMPLES);
        Ok(windows)
    }
    fn partial(&mut self, end: f64) -> Option<Window> {
        let window = self.model.partial(end);
        self.record(&window, self.emit_partial);
        window
    }
    fn flush(&mut self, end: f64) -> Option<Window> {
        let window = self.model.flush(end);
        self.record(&window, false);
        window
    }
    fn lookback_seconds(&self) -> f64 {
        self.model.lookback_seconds()
    }
    fn close(&mut self) -> Result<()> {
        self.model.close()
    }
}

#[test]
fn captured_flush_marks_final_window_with_emit_partial_false() {
    let frames = Arc::new(AtomicUsize::new(0));
    let speech = PlaybackSpeech {
        frames: frames.clone(),
        resets: Arc::default(),
        probabilities: vec![1.0],
    };
    let pcm = [0.1; VAD_FRAME];
    let endpoint = PlaybackEndpoint {
        frames,
        pcm: Arc::from(pcm.as_slice()),
        probes: Mutex::default(),
    };
    let model = ModelSegmenter::new(
        Box::new(speech),
        Arc::new(endpoint),
        EndpointOptions::default(),
    )
    .unwrap();
    let windows = Arc::new(Mutex::new(Vec::new()));
    let mut captured = CapturedSegmenter {
        model,
        windows: windows.clone(),
        emit_partial: true,
    };
    assert!(captured.feed(&pcm, 0.0).unwrap().is_empty());
    let window = captured.flush(VAD_FRAME as f64 / 16000.0).unwrap();
    assert_eq!(window.boundary, "end");
    assert_eq!(
        *windows.lock().unwrap(),
        [RecordedWindow::from_window(&window, false)]
    );
}

#[test]
#[ignore = "requires CPU JSONL recordings and decoded PCM in LC_ORACLE_DIR"]
fn replay_cpu_c1_to_c4_model_segmenter() {
    let root = std::env::var_os("LC_ORACLE_DIR").expect("set LC_ORACLE_DIR to work/rust/oracle");
    let root = Path::new(&root);
    for (case, languages) in [
        ("C1", &["auto", "zh"][..]),
        ("C2", &["auto", "ja"][..]),
        ("C3", &["auto", "en"][..]),
        ("C4", &["zh"][..]),
    ] {
        for &language in languages {
            for mode in ["M1", "M3"] {
                let replay = Replay::read(root, case, mode, language);
                eprintln!(
                    "{case}/{mode}/{language}: {} frames, {} probes, {} windows",
                    replay.vad.len(),
                    replay.endpoint.len(),
                    replay.windows.len()
                );
                replay.check(PACKET_SAMPLES);
                if mode == "M1" {
                    for packet in [1, 511, 4097, 16000] {
                        replay.check(packet);
                    }
                }
            }
        }
    }
}
