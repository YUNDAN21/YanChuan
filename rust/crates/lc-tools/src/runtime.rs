use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use lc_asr_audio_file::AudioDecoder;
use lc_asr_core::{
    AsrError, AudioChunks, AudioData, AudioSource, Cancellation, EventStream, FileDecoder,
    LiveRecognizer, Result, SAMPLE_RATE, StreamEvent, WindowSegmenter,
};
use lc_asr_native::{NativeQwenEngine, NativeQwenOptions};
use lc_asr_pipeline::{PCMStream, Recognizer, RecognizerOptions, StreamOptions};
use lc_asr_segment::{EndpointOptions, ModelSegmenter};
use lc_capture::{
    Capture, CaptureState, CaptureStatus, SessionCallbacks, SessionRunner, StopSignal,
};
use lc_endpoint_smart_turn::SmartTurnEndpoint;
use lc_ort::{DEFAULT_CPU_THREADS, cpu_session};
use lc_vad_silero::SileroVADModel;
use serde_json::json;

use crate::CliResult;
use crate::args::Settings;
use crate::matrix::Scenario;
use crate::trace::{
    FeatureSession, RATE, SharedTrace, Trace, TracedEndpoint, TracedEngine, TracedSegmenter,
    TracedSpeech, sample,
};

pub const PACKET: usize = 1600;
const SILENCE: usize = SAMPLE_RATE as usize;

pub fn native_options(settings: &Settings) -> NativeQwenOptions {
    let mut options = NativeQwenOptions::new(
        settings.models.join("native/qwen3-asr-0.6b-q8_0.gguf"),
        settings.native_dir.join("crispasr.dll"),
    );
    options.device.clone_from(&settings.device);
    options.threads = settings.threads;
    options
}

pub fn decode_stream(path: &Path) -> Result<Vec<f32>> {
    let mut pcm = Vec::new();
    for chunk in AudioDecoder::default().chunks(
        AudioSource::Path(path),
        RecognizerOptions::default().chunk_seconds,
    ) {
        pcm.extend(chunk?.audio.into_samples());
    }
    pcm.resize(pcm.len() + SILENCE, 0.0);
    Ok(pcm)
}

pub fn make_segmenter(
    settings: &Settings,
    trace: Option<SharedTrace>,
    mut record_phase: impl FnMut(&str, f64),
) -> Result<Box<dyn WindowSegmenter>> {
    let vad_path = settings.models.join("endpoint/silero_vad.onnx");
    let endpoint_path = settings.models.join("endpoint/smart-turn-v3.2-cpu.onnx");
    let started = Instant::now();
    let vad = SileroVADModel::from_path(&vad_path, &settings.ort_dll)?;
    vad.prepare()?;
    record_phase("vad_prepare", started.elapsed().as_secs_f64());

    let started = Instant::now();
    let session = Arc::new(cpu_session(
        endpoint_path,
        &settings.ort_dll,
        DEFAULT_CPU_THREADS,
    )?);
    let options = EndpointOptions::default();
    let speech = vad.create_detector();
    let traced = trace
        .as_ref()
        .filter(|trace| trace.lock().unwrap().detailed);
    let (detector, features) = if let Some(trace) = traced {
        let features = Arc::new(FeatureSession {
            inner: session,
            trace: trace.clone(),
            active: AtomicBool::new(false),
        });
        (SmartTurnEndpoint::new(features.clone()), Some(features))
    } else {
        (SmartTurnEndpoint::new(session), None)
    };
    detector.prepare()?;
    record_phase("endpoint_prepare", started.elapsed().as_secs_f64());

    let frame_samples = lc_asr_core::SpeechDetector::frame_samples(&speech);
    let model = if let (Some(trace), Some(features)) = (traced, features) {
        features.active.store(true, Ordering::Relaxed);
        ModelSegmenter::new(
            Box::new(TracedSpeech {
                inner: Box::new(speech),
                trace: trace.clone(),
                threshold: options.speech_threshold,
            }),
            Arc::new(TracedEndpoint {
                inner: Arc::new(detector),
                trace: trace.clone(),
                frame_samples,
            }),
            options,
        )?
    } else {
        ModelSegmenter::new(Box::new(speech), Arc::new(detector), options)?
    };
    Ok(match trace {
        Some(trace) => Box::new(TracedSegmenter::new(model, trace, frame_samples)),
        None => Box::new(model),
    })
}

pub fn transcribe(settings: &Settings, input: &Path, language: &str, file: bool) -> Result<()> {
    let engine = NativeQwenEngine::new(native_options(settings))?;
    let recognizer = Recognizer::new(Arc::new(engine), None, RecognizerOptions::default())?;
    let result = (|| {
        if file {
            recognizer.prepare(None)?;
            let result = recognizer.transcribe_file(
                AudioSource::Path(input),
                Some(language),
                "",
                None,
                None,
                None,
            )?;
            for sentence in result.semantic_sections {
                println!("{}", sentence.text);
            }
        } else {
            let pcm = decode_stream(input)?;
            let segmenter = make_segmenter(settings, None, |_, _| {})?;
            recognizer.prepare(None)?;
            let mut stream =
                recognizer.create_stream(Some(language), "", None, Some(segmenter), None)?;
            let mut print = |events: Vec<StreamEvent>| {
                for event in events {
                    if let Some(sentence) = event.sentence {
                        println!("{}", sentence.text);
                    }
                }
            };
            drive(&mut stream, &pcm, PACKET, true, &mut print)?;
        }
        Ok(())
    })();
    result.and(recognizer.close())
}

pub fn drive(
    stream: &mut dyn EventStream,
    pcm: &[f32],
    packet: usize,
    emit_partial: bool,
    receive: &mut dyn FnMut(Vec<StreamEvent>),
) -> Result<()> {
    for chunk in pcm.chunks(packet) {
        receive(stream.feed(chunk, emit_partial)?);
    }
    receive(stream.finish()?);
    Ok(())
}

pub fn dump(settings: &Settings, scenario: &Scenario, out: &Path) -> CliResult<bool> {
    let packet = match scenario.mode.as_str() {
        "M4" => Some(SAMPLE_RATE as usize),
        "M5" => None,
        _ => Some(scenario.packet),
    };
    let ort_version = (scenario.mode != "M5")
        .then(|| dll_version(&settings.ort_dll))
        .flatten();
    let trace = Trace::shared(
        json!({
            "kind": "meta", "case": scenario.case, "mode": scenario.mode,
            "language": scenario.language, "device": settings.device, "threads": settings.threads,
            "rust_version": option_env!("LC_RUST_VERSION"),
            "numpy_version": null, "onnxruntime_version": ort_version, "crispasr_version": null,
            "input": scenario.input, "sample_rate": SAMPLE_RATE,
            "input_samples": 0, "appended_silence_samples": 0, "packet_samples": packet,
        }),
        true,
    );
    let result = dump_run(settings, scenario, &trace);
    let mut trace = trace.lock().unwrap();
    if scenario.mode == "M5" {
        trace.meta["input_samples"] = trace.pcm.len().into();
        trace.file_rms(
            wave_is_16k(&scenario.source),
            RecognizerOptions::default().chunk_seconds,
        );
    }
    match &result {
        Ok(()) => trace.add("end", json!({ "ok": true })),
        Err(error) => {
            eprintln!("{error}");
            trace.add(
                "end",
                json!({
                    "ok": false, "error_code": error.code, "error_message": error.message,
                }),
            );
        }
    }
    trace.save(out)?;
    Ok(result.is_ok())
}

fn dump_run(settings: &Settings, scenario: &Scenario, trace: &SharedTrace) -> Result<()> {
    let engine = TracedEngine {
        inner: NativeQwenEngine::new(native_options(settings))?,
        trace: trace.clone(),
    };
    let decoder = (scenario.mode == "M5").then(|| {
        Arc::new(TracedFileDecoder {
            trace: trace.clone(),
        }) as Arc<dyn FileDecoder>
    });
    let recognizer = Arc::new(Recognizer::new(
        Arc::new(engine),
        decoder,
        RecognizerOptions::default(),
    )?);
    let result = if scenario.mode == "M5" {
        dump_file(&recognizer, scenario, trace)
    } else {
        dump_stream(settings, scenario, trace, &recognizer)
    };
    trace.lock().unwrap().meta["crispasr_version"] = json!(recognizer.status().runtime_version);
    result.and(recognizer.close())
}

fn dump_file(recognizer: &Recognizer, scenario: &Scenario, trace: &SharedTrace) -> Result<()> {
    recognizer.prepare(None)?;
    let mut sentences = 0;
    let mut progress = |item: lc_asr_core::FileProgress| {
        let mut trace = trace.lock().unwrap();
        trace.event("final", &item.segment);
        sentences += item.semantic_sections.len();
        for sentence in item.semantic_sections {
            trace.event("sentence", &sentence);
        }
        Ok(())
    };
    let result = recognizer.transcribe_file(
        AudioSource::Path(&scenario.source),
        Some(&scenario.language),
        "",
        Some(&mut progress),
        None,
        None,
    )?;
    for sentence in &result.semantic_sections[sentences..] {
        trace.lock().unwrap().event("sentence", sentence);
    }
    Ok(())
}

fn dump_stream(
    settings: &Settings,
    scenario: &Scenario,
    trace: &SharedTrace,
    recognizer: &Arc<Recognizer>,
) -> Result<()> {
    let pcm = decode_stream(&scenario.source)?;
    {
        let mut record = trace.lock().unwrap();
        record.meta["input_samples"] = (pcm.len() - SILENCE).into();
        record.meta["appended_silence_samples"] = SILENCE.into();
    }
    let pcm: Arc<[f32]> = pcm.into();
    let live = TracedLiveRecognizer {
        recognizer: recognizer.clone(),
        trace: trace.clone(),
        capture: scenario.mode == "M4",
    };
    let result = if live.capture {
        let capture = Arc::new(FileCapture {
            pcm: pcm.clone(),
            trace: trace.clone(),
        });
        let paths = settings.clone();
        let factory_trace = trace.clone();
        let runner = SessionRunner::new(
            Arc::new(live),
            move || make_segmenter(&paths, Some(factory_trace.clone()), |_, _| {}),
            move || Ok(capture.clone()),
        );
        let mut on_events = |events| {
            let mut trace = trace.lock().unwrap();
            let checkpoint = trace.event_checkpoint();
            trace.stream_events(checkpoint, events);
        };
        let mut on_state = |state: lc_capture::SessionState| {
            trace
                .lock()
                .unwrap()
                .add("state", json!({ "state": state.as_str() }));
        };
        let mut on_warning = |message: &str| {
            trace
                .lock()
                .unwrap()
                .add("warning", json!({ "message": message }));
        };
        let mut callbacks = SessionCallbacks::new(&mut on_events, &mut on_state);
        callbacks.on_warning = Some(&mut on_warning);
        runner.run(
            &scenario.language,
            &StopSignal::default(),
            &NeverCancel,
            callbacks,
        )
    } else {
        (|| {
            let segmenter = make_segmenter(settings, Some(trace.clone()), |_, _| {})?;
            live.prepare(None)?;
            let mut stream = live.create_stream(Some(&scenario.language), segmenter)?;
            drive(
                stream.as_mut(),
                &pcm,
                scenario.packet,
                scenario.mode != "M3",
                &mut |_| {},
            )
        })()
    };
    trace.lock().unwrap().pcm = pcm.to_vec();
    result
}

pub fn observed_stream(
    recognizer: Arc<Recognizer>,
    language: Option<&str>,
    segmenter: Box<dyn WindowSegmenter>,
    trace: SharedTrace,
) -> Result<PCMStream<'static>> {
    let options = StreamOptions {
        semantic_seconds: recognizer.options().semantic_seconds,
        ..StreamOptions::default()
    };
    Ok(
        PCMStream::from_shared(recognizer, language, "", options, Some(segmenter), None)?
            .with_window_observer(move |_, start, end, silent| {
                let mut trace = trace.lock().unwrap();
                trace.span = (start, end);
                if silent {
                    trace.asr("", "unknown", true);
                }
            }),
    )
}

struct TracedLiveRecognizer {
    recognizer: Arc<Recognizer>,
    trace: SharedTrace,
    capture: bool,
}

impl LiveRecognizer for TracedLiveRecognizer {
    fn prepare(&self, observer: Option<&lc_asr_core::StartupObserver<'_>>) -> Result<()> {
        self.recognizer.prepare(observer)
    }

    fn create_stream(
        &self,
        language: Option<&str>,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>> {
        let inner = observed_stream(
            self.recognizer.clone(),
            language,
            segmenter,
            self.trace.clone(),
        )?;
        Ok(Box::new(TracedStream {
            inner,
            trace: self.trace.clone(),
            capture: self.capture,
        }))
    }
}

struct TracedStream {
    inner: PCMStream<'static>,
    trace: SharedTrace,
    capture: bool,
}

impl EventStream for TracedStream {
    fn feed(&mut self, samples: &[f32], emit_partial: bool) -> Result<Vec<StreamEvent>> {
        let checkpoint = {
            let mut trace = self.trace.lock().unwrap();
            trace.emit_partial = emit_partial;
            if self.capture {
                let (cursor, end) = trace.capture_span;
                trace.add(
                    "feed",
                    json!({ "cursor": cursor, "end": end, "emit_partial": emit_partial }),
                );
            }
            trace.event_checkpoint()
        };
        let events = self.inner.feed(samples, emit_partial)?;
        if self.capture {
            return Ok(events);
        }
        self.trace.lock().unwrap().stream_events(checkpoint, events);
        Ok(Vec::new())
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        let checkpoint = {
            let mut trace = self.trace.lock().unwrap();
            trace.emit_partial = false;
            trace.event_checkpoint()
        };
        let events = self.inner.finish()?;
        if self.capture {
            return Ok(events);
        }
        self.trace.lock().unwrap().stream_events(checkpoint, events);
        Ok(Vec::new())
    }

    fn cancel(&mut self) -> Result<()> {
        self.inner.cancel()
    }
    fn closed(&self) -> bool {
        self.inner.closed()
    }
}

struct TracedFileDecoder {
    trace: SharedTrace,
}

impl FileDecoder for TracedFileDecoder {
    fn chunks<'a>(&'a self, source: AudioSource<'a>, chunk_seconds: f64) -> AudioChunks<'a> {
        static DECODER: AudioDecoder = AudioDecoder {
            max_bytes: None,
            max_seconds: None,
        };
        Box::new(DECODER.chunks(source, chunk_seconds).map(|item| {
            let chunk = item?;
            self.trace.lock().unwrap().chunk(&chunk);
            Ok(chunk)
        }))
    }
}

struct NeverCancel;

impl Cancellation for NeverCancel {
    fn is_set(&self) -> bool {
        false
    }
}

struct FileCapture {
    pcm: Arc<[f32]>,
    trace: SharedTrace,
}

impl Capture for FileCapture {
    fn start(&self) -> Result<()> {
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        Ok(())
    }
    fn heartbeat(&self) {}

    fn status(&self) -> CaptureStatus {
        CaptureStatus::new(CaptureState::Stopped, self.pcm.len() as f64 / RATE)
    }

    fn window(&self, start: f64, end: f64) -> Result<AudioData> {
        self.trace.lock().unwrap().capture_span = (start, end);
        let range = sample(start)..sample(end);
        let pcm = self
            .pcm
            .get(range)
            .ok_or_else(|| AsrError::new("invalid_audio_window", "文件采集请求超出音频范围。"))?;
        AudioData::from_pcm16k(pcm, None)
    }
}

// Recover the sample rate for the optional RMS evidence without decoding a second time.
fn wave_is_16k(path: &Path) -> bool {
    fn read_rate(path: &Path) -> std::io::Result<Option<u32>> {
        let mut file = File::open(path)?;
        let mut header = [0; 12];
        file.read_exact(&mut header)?;
        if !matches!(&header[..4], b"RIFF" | b"RF64") || &header[8..] != b"WAVE" {
            return Ok(None);
        }
        loop {
            let mut chunk = [0; 8];
            file.read_exact(&mut chunk)?;
            let size = u32::from_le_bytes(chunk[4..].try_into().unwrap());
            if &chunk[..4] == b"fmt " && size >= 16 {
                let mut format = [0; 8];
                file.read_exact(&mut format)?;
                return Ok(Some(u32::from_le_bytes(format[4..].try_into().unwrap())));
            }
            if &chunk[..4] == b"data" {
                return Ok(None);
            }
            file.seek(SeekFrom::Current(i64::from(size) + i64::from(size % 2)))?;
        }
    }
    matches!(read_rate(path), Ok(Some(SAMPLE_RATE)))
}
fn dll_version(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null_mut, read_unaligned};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };

    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut handle = 0;
    // SAFETY: The filename is terminated and the API writes at most one u32 to handle.
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0_u8; size as usize];
    // SAFETY: data has exactly the length passed to the API and path remains valid.
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let mut version = null_mut();
    let mut length = 0;
    let root = [u16::from(b'\\'), 0];
    // SAFETY: data holds a Windows version block and the subblock selector is terminated.
    if unsafe {
        VerQueryValueW(
            data.as_ptr().cast(),
            root.as_ptr(),
            &mut version,
            &mut length,
        )
    } == 0
        || version.is_null()
        || (length as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>()
    {
        return None;
    }
    // SAFETY: The root query succeeded and reported enough bytes for VS_FIXEDFILEINFO.
    let info = unsafe { read_unaligned(version.cast::<VS_FIXEDFILEINFO>()) };
    let (high, low) = (info.dwProductVersionMS, info.dwProductVersionLS);
    Some(format!("{}.{}.{}", high >> 16, high & 0xffff, low >> 16))
}
