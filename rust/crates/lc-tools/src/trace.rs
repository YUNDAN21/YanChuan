use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use lc_asr_core::{
    AudioChunk, AudioData, EndpointDetector, EngineStatus, Recognition, RecognitionEngine, Result,
    SAMPLE_RATE, Serializable, SpeechDetector, StreamEvent, StreamEventKind, Window,
    WindowSegmenter,
};
use lc_asr_dsp::mean_f32;
use lc_asr_segment::EndpointOptions;
use lc_ort::{InferenceSession, Tensor};
use lc_pycompat::{JsonOptions, json_dumps, round_half_even_i64};
use serde_json::{Value, json};

use crate::CliResult;
use crate::runtime::PACKET;

pub const RATE: f64 = SAMPLE_RATE as f64;
pub type SharedTrace = Arc<Mutex<Trace>>;

pub fn sample(seconds: f64) -> usize {
    round_half_even_i64(seconds * RATE) as usize
}

pub struct Trace {
    pub meta: Value,
    pub pcm: Vec<f32>,
    pub emit_partial: bool,
    pub span: (usize, usize),
    pub capture_span: (f64, f64),
    pub windows: usize,
    pub inference_calls: usize,
    pub detailed: bool,
    records: Vec<Value>,
    voiced: Vec<bool>,
    probes: Vec<(usize, f64)>,
    features: Vec<(Vec<usize>, Vec<f32>)>,
    file_chunk_lengths: Vec<usize>,
    calls: usize,
}

impl Trace {
    pub fn shared(meta: Value, detailed: bool) -> SharedTrace {
        Arc::new(Mutex::new(Self {
            meta,
            pcm: Vec::new(),
            emit_partial: false,
            span: (0, 0),
            capture_span: (0.0, 0.0),
            windows: 0,
            inference_calls: 0,
            detailed,
            records: Vec::new(),
            voiced: Vec::new(),
            probes: Vec::new(),
            features: Vec::new(),
            file_chunk_lengths: Vec::new(),
            calls: 0,
        }))
    }

    pub fn add(&mut self, kind: &str, mut fields: Value) {
        if self.detailed {
            fields["kind"] = kind.into();
            self.records.push(fields);
        }
    }

    pub fn asr(&mut self, text: &str, language: &str, silent: bool) {
        self.inference_calls += usize::from(!silent);
        if self.detailed {
            let mut fields = json!({
                "call": self.calls, "start_sample": self.span.0, "end_sample": self.span.1,
                "text": text, "language": language,
            });
            if silent {
                fields["skipped_silent"] = true.into();
            }
            self.add("asr", fields);
            self.calls += 1;
        }
    }

    pub fn event(&mut self, kind: &str, value: &impl Serializable) {
        let mut fields = value.to_dict();
        fields
            .as_object_mut()
            .unwrap()
            .shift_remove("inference_seconds");
        fields["event"] = kind.into();
        self.add("event", fields);
    }

    pub fn event_checkpoint(&self) -> usize {
        self.records.len()
    }

    // Python yields each event as recognition completes. Rust returns the batch at the
    // end of feed, so insert each segment and its sentences after the producing ASR.
    pub fn stream_events(&mut self, from: usize, events: Vec<StreamEvent>) {
        if !self.detailed || events.is_empty() {
            return;
        }
        let mut events = events.into_iter().peekable();
        for record in self.records.split_off(from) {
            let asr = record["kind"] == "asr";
            self.records.push(record);
            if asr && let Some(event) = events.next() {
                self.stream_event(event);
                while events
                    .peek()
                    .is_some_and(|event| event.kind == StreamEventKind::Sentence)
                {
                    self.stream_event(events.next().unwrap());
                }
            }
        }
        for event in events {
            self.stream_event(event);
        }
    }

    fn stream_event(&mut self, event: StreamEvent) {
        match event.kind {
            StreamEventKind::Partial => self.event("partial", &event.segment.unwrap()),
            StreamEventKind::Final => self.event("final", &event.segment.unwrap()),
            StreamEventKind::Sentence => self.event("sentence", &event.sentence.unwrap()),
        }
    }

    pub fn chunk(&mut self, chunk: &AudioChunk) {
        self.windows += 1;
        if self.detailed {
            self.add(
                "chunk",
                json!({
                    "index": self.file_chunk_lengths.len(), "start": chunk.start, "end": chunk.end,
                    "boundary": chunk.boundary,
                }),
            );
            self.file_chunk_lengths.push(chunk.audio.samples().len());
            self.pcm.extend_from_slice(chunk.audio.samples());
        }
        self.span = (sample(chunk.start), sample(chunk.end));
        if chunk.audio.is_silent() {
            self.asr("", "unknown", true);
        }
    }

    pub fn file_rms(&mut self, continuous_16k: bool, chunk_seconds: f64) {
        // On a native 16 kHz input the PCM across adjacent chunks is the same PCM
        // that the decoder inspected before making the cut. After resampling, the
        // next chunk has been resampled afresh, so only use the current chunk.
        let mut pcm_start = 0;
        let chunks = self.records.iter_mut().filter(|row| row["kind"] == "chunk");
        for (chunk, &pcm_length) in chunks.zip(&self.file_chunk_lengths) {
            let start = sample(chunk["start"].as_f64().unwrap());
            let end = sample(chunk["end"].as_f64().unwrap());
            let length = end - start;
            if chunk["boundary"] != "end" {
                let window = sample(chunk_seconds);
                let pcm_end = if continuous_16k {
                    self.pcm.len()
                } else {
                    pcm_start + pcm_length
                };
                let available = pcm_end.saturating_sub(pcm_start).min(window);
                let mut candidates = serde_json::Map::new();
                let mut cut_frame = None;
                for index in (window as f64 * 0.8) as usize / PACKET..available / PACKET {
                    let offset = index * PACKET;
                    let mut squares = [0.0; PACKET];
                    for (square, &value) in squares
                        .iter_mut()
                        .zip(&self.pcm[pcm_start + offset..pcm_start + offset + PACKET])
                    {
                        *square = value * value;
                    }
                    let rms = f64::from(mean_f32(&squares).sqrt());
                    candidates.insert((start + offset).to_string(), json!(rms));
                    if chunk["boundary"] == "pause"
                        && rms < 0.003
                        && (offset + PACKET).abs_diff(length) <= 1
                    {
                        cut_frame = Some(start + offset);
                    }
                }
                if !candidates.is_empty() {
                    chunk["rms_frames"] = Value::Object(candidates);
                }
                if let Some(frame) = cut_frame {
                    chunk["rms_cut_frame"] = frame.into();
                }
            }
            pcm_start += pcm_length;
        }
    }

    pub fn save(&self, out: &Path) -> CliResult<()> {
        let directory = out
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(directory)?;
        let features = directory.join("features");
        let prefix = format!(
            "{}__probe",
            out.file_stem()
                .ok_or("output has no filename")?
                .to_string_lossy()
        );
        if features.is_dir() {
            for entry in fs::read_dir(&features)? {
                let entry = entry?;
                let name = entry.file_name();
                if let Some((probe, extension)) = name
                    .to_str()
                    .and_then(|name| name.strip_prefix(&prefix))
                    .and_then(|tail| tail.split_once('.'))
                    && matches!(extension, "f32" | "json")
                    && probe.parse::<usize>().is_ok()
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        if !self.features.is_empty() {
            fs::create_dir_all(&features)?;
        }
        for (probe, (shape, data)) in self.features.iter().enumerate() {
            let name = format!("{prefix}{probe}");
            write_f32(&features.join(format!("{name}.f32")), data)?;
            fs::write(
                features.join(format!("{name}.json")),
                serde_json::to_vec(&json!({ "dtype": "f32", "shape": shape }))?,
            )?;
        }
        write_f32(&out.with_extension("f32"), &self.pcm)?;
        let pending = out.with_extension("jsonl.tmp");
        let mut writer = BufWriter::new(File::create(&pending)?);
        for row in std::iter::once(&self.meta).chain(&self.records) {
            writeln!(
                writer,
                "{}",
                json_dumps(
                    row,
                    JsonOptions {
                        ensure_ascii: false,
                        allow_nan: false,
                        ..JsonOptions::default()
                    }
                )?
            )?;
        }
        writer.flush()?;
        drop(writer);
        fs::rename(pending, out)?;
        Ok(())
    }
}

fn write_f32(path: &Path, data: &[f32]) -> std::io::Result<()> {
    let mut output = BufWriter::new(File::create(path)?);
    for sample in data {
        output.write_all(&sample.to_le_bytes())?;
    }
    output.flush()
}

pub struct TracedEngine {
    pub inner: lc_asr_native::NativeQwenEngine,
    pub trace: SharedTrace,
}

impl RecognitionEngine for TracedEngine {
    fn load(&self) -> Result<()> {
        self.inner.load()
    }
    fn warmup(&self) -> Result<()> {
        self.inner.warmup()
    }
    fn close(&self) -> Result<()> {
        self.inner.close()
    }
    fn status(&self) -> EngineStatus {
        self.inner.status()
    }

    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<Recognition> {
        let result = self.inner.recognize(audio, language, context)?;
        self.trace
            .lock()
            .unwrap()
            .asr(&result.text, &result.language, false);
        Ok(result)
    }
}

pub struct TracedSpeech {
    pub inner: Box<dyn SpeechDetector>,
    pub trace: SharedTrace,
    pub threshold: f64,
}

impl SpeechDetector for TracedSpeech {
    fn frame_samples(&self) -> usize {
        self.inner.frame_samples()
    }
    fn reset(&mut self) {
        self.inner.reset();
    }

    fn probability(&mut self, pcm: &[f32]) -> Result<f64> {
        let p = self.inner.probability(pcm)?;
        let mut trace = self.trace.lock().unwrap();
        let frame = trace.voiced.len();
        trace.voiced.push(p >= self.threshold);
        trace.add("vad", json!({ "frame": frame, "p": p }));
        Ok(p)
    }
}

pub struct FeatureSession {
    pub inner: Arc<dyn InferenceSession>,
    pub trace: SharedTrace,
    pub active: std::sync::atomic::AtomicBool,
}

impl InferenceSession for FeatureSession {
    fn providers(&self) -> &[&str] {
        self.inner.providers()
    }

    fn run(&self, inputs: &[(&str, Tensor<'_>)]) -> Result<Vec<Vec<f32>>> {
        if self.active.load(std::sync::atomic::Ordering::Relaxed) {
            let mut trace = self.trace.lock().unwrap();
            if trace.probes.len() < 3
                && let Some((_, Tensor::F32 { shape, data })) =
                    inputs.iter().find(|(name, _)| *name == "input_features")
            {
                trace.features.push((shape.to_vec(), data.to_vec()));
            }
        }
        self.inner.run(inputs)
    }
}

pub struct TracedEndpoint {
    pub inner: Arc<dyn EndpointDetector>,
    pub trace: SharedTrace,
    pub frame_samples: usize,
}

impl EndpointDetector for TracedEndpoint {
    fn context_samples(&self) -> usize {
        self.inner.context_samples()
    }

    fn probability(&self, pcm: &[f32]) -> Result<f64> {
        let p = self.inner.probability(pcm)?;
        let mut trace = self.trace.lock().unwrap();
        let probe = trace.probes.len();
        let frame = trace.voiced.len() - 1;
        trace.probes.push((frame, p));
        trace.add("endpoint", json!({
            "probe": probe, "frame": frame, "context_start": (frame + 1) * self.frame_samples - pcm.len(),
            "context_samples": pcm.len(), "p": p,
        }));
        Ok(p)
    }
}

pub struct TracedSegmenter {
    inner: lc_asr_segment::ModelSegmenter,
    trace: SharedTrace,
    frame_samples: usize,
    options: EndpointOptions,
    next_start_frame: usize,
}

impl TracedSegmenter {
    pub fn new(
        inner: lc_asr_segment::ModelSegmenter,
        trace: SharedTrace,
        frame_samples: usize,
    ) -> Self {
        let options = *inner.options();
        Self {
            inner,
            trace,
            frame_samples,
            options,
            next_start_frame: 0,
        }
    }

    fn record(&mut self, window: &Window) {
        let mut trace = self.trace.lock().unwrap();
        trace.windows += 1;
        if !trace.detailed {
            return;
        }
        let mut fields = json!({
            "segment_id": window.segment_id, "start": window.start, "end": window.end,
            "final": window.final_, "boundary": window.boundary, "emit_partial": trace.emit_partial,
        });
        let frame_at = |seconds| (sample(seconds) / self.frame_samples).saturating_sub(1);
        let mut final_frame = None;
        match window.boundary.as_str() {
            "semantic_endpoint" | "silence_timeout" => {
                let last_voice = frame_at(window.end - self.options.post_roll_seconds);
                if trace.voiced.get(last_voice) == Some(&true) {
                    fields["end_vad_frame"] = last_voice.into();
                    if window.boundary == "semantic_endpoint" {
                        let frames =
                            sample(self.options.silence_seconds).div_ceil(self.frame_samples);
                        let expected = last_voice + frames;
                        if let Some(probe) =
                            trace.probes.iter().position(|&(frame, probability)| {
                                frame == expected && probability >= self.options.endpoint_threshold
                            })
                        {
                            fields["trigger_endpoint_probe"] = probe.into();
                            final_frame = Some(expected);
                        }
                    } else {
                        let frames =
                            sample(self.options.max_wait_seconds).div_ceil(self.frame_samples);
                        final_frame = Some(last_voice + frames);
                    }
                    if let Some(frame) = final_frame {
                        fields["trigger_vad_frame"] = frame.into();
                    }
                }
            }
            "max_duration" => final_frame = Some(frame_at(window.end)),
            _ => {}
        }
        let last = final_frame.map_or(trace.voiced.len(), |frame| frame + 1);
        if let Some(frame) = trace
            .voiced
            .get(self.next_start_frame..last)
            .and_then(|frames| frames.iter().position(|&voiced| voiced))
        {
            fields["start_vad_frame"] = (self.next_start_frame + frame).into();
        }
        if let Some(frame) = final_frame {
            self.next_start_frame = frame + 1;
        }
        trace.add("window", fields);
    }
}

impl WindowSegmenter for TracedSegmenter {
    fn start(&self) -> Option<f64> {
        self.inner.start()
    }
    fn lookback_seconds(&self) -> f64 {
        self.inner.lookback_seconds()
    }
    fn close(&mut self) -> Result<()> {
        self.inner.close()
    }

    fn feed(&mut self, pcm: &[f32], offset: f64) -> Result<Vec<Window>> {
        let windows = self.inner.feed(pcm, offset)?;
        for window in &windows {
            self.record(window);
        }
        Ok(windows)
    }

    fn partial(&mut self, end: f64) -> Option<Window> {
        let window = self.inner.partial(end)?;
        self.record(&window);
        Some(window)
    }

    fn flush(&mut self, end: f64) -> Option<Window> {
        let window = self.inner.flush(end)?;
        self.record(&window);
        Some(window)
    }
}
