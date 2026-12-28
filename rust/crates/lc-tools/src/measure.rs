use std::io;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use lc_asr_core::{SAMPLE_RATE, StartupEvent, StartupState};
use lc_asr_native::NativeQwenEngine;
use lc_asr_pipeline::{Recognizer, RecognizerOptions};
use serde_json::{Value, json};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::{
    CliResult,
    args::Settings,
    matrix::Scenario,
    runtime::{PACKET, decode_stream, drive, make_segmenter, native_options, observed_stream},
    trace::{Trace, TracedEngine},
};

const INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
struct Memory {
    private_usage: usize,
    working_set_size: usize,
    peak_working_set_size: usize,
}

impl Memory {
    fn read() -> io::Result<Self> {
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: size,
            ..Default::default()
        };
        // SAFETY: The current-process pseudohandle is valid and the pointer refers to
        // a writable PROCESS_MEMORY_COUNTERS_EX of the exact declared byte size.
        if unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                size,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            private_usage: counters.PrivateUsage,
            working_set_size: counters.WorkingSetSize,
            peak_working_set_size: counters.PeakWorkingSetSize,
        })
    }

    fn as_json(self) -> Value {
        json!({ "private_usage": self.private_usage, "working_set_size": self.working_set_size })
    }

    fn include(&mut self, other: Self) {
        self.private_usage = self.private_usage.max(other.private_usage);
        self.working_set_size = self.working_set_size.max(other.working_set_size);
    }
}

pub fn run(settings: &Settings, case: &'static str) -> CliResult<()> {
    let scenario = Scenario::new(case, "M1", "zh", None, PACKET)?;
    let mut peak = Memory::read()?;
    let result = thread::scope(|scope| -> CliResult<_> {
        let (stop, sample_until) = mpsc::channel::<()>();
        let peak = &mut peak;
        let sampler = scope.spawn(move || {
            catch_unwind(AssertUnwindSafe(|| -> io::Result<()> {
                while let Err(mpsc::RecvTimeoutError::Timeout) = sample_until.recv_timeout(INTERVAL)
                {
                    peak.include(Memory::read()?);
                }
                Ok(())
            }))
        });
        let result = measure(settings, &scenario);
        drop(stop);
        sampler
            .join()
            .map_err(|_| "memory sampler panicked")?
            .map_err(|_| "memory sampler panicked")??;
        result
    })?;
    let (mut report, warm, processed) = result;
    peak.include(warm);
    peak.include(processed);
    peak.working_set_size = processed.peak_working_set_size;
    report["memory_bytes"] = json!({
        "after_warmup": warm.as_json(), "after_processing": processed.as_json(),
        "peak": peak.as_json(), "private_usage_sample_interval_ms": INTERVAL.as_millis(),
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn measure(settings: &Settings, scenario: &Scenario) -> CliResult<(Value, Memory, Memory)> {
    let phases = Arc::new(Mutex::new(json!({})));
    let started = Instant::now();
    lc_ort::initialize(&settings.ort_dll)?;
    phases.lock().unwrap()["ort_initialize"] = started.elapsed().as_secs_f64().into();

    let trace = Trace::shared(Value::Null, false);
    let segmenter = make_segmenter(settings, Some(trace.clone()), |phase, seconds| {
        phases.lock().unwrap()[phase] = seconds.into();
    })?;
    let observed_phases = phases.clone();
    let observer = Arc::new(move |event: StartupEvent| {
        if event.state == StartupState::Completed
            && matches!(
                event.stage.as_str(),
                "native_library"
                    | "native_model_validate"
                    | "native_weights"
                    | "engine_load"
                    | "warmup"
            )
        {
            observed_phases.lock().unwrap()[&event.stage] = event.seconds.into();
        }
    });
    let engine = TracedEngine {
        inner: NativeQwenEngine::with_progress(native_options(settings), observer.clone())?,
        trace: trace.clone(),
    };
    let recognizer = Arc::new(Recognizer::new(
        Arc::new(engine),
        None,
        RecognizerOptions::default(),
    )?);
    let result = (|| -> CliResult<_> {
        recognizer.prepare(Some(observer.as_ref()))?;
        let warm = Memory::read()?;
        let started = Instant::now();
        let pcm = decode_stream(&scenario.source)?;
        phases.lock().unwrap()["decode"] = started.elapsed().as_secs_f64().into();
        let mut stream = observed_stream(
            recognizer.clone(),
            Some(&scenario.language),
            segmenter,
            trace.clone(),
        )?;
        let started = Instant::now();
        drive(&mut stream, &pcm, PACKET, true, &mut |_| {})?;
        let seconds = started.elapsed().as_secs_f64();
        let processed = Memory::read()?;
        let audio_seconds = pcm.len() as f64 / f64::from(SAMPLE_RATE);
        let trace = trace.lock().unwrap();
        let mut phases = phases.lock().unwrap();
        let load = phases["engine_load"]
            .as_f64()
            .ok_or("missing engine load timing")?;
        let library = phases["native_library"]
            .as_f64()
            .ok_or("missing native library timing")?;
        phases["engine_load"] = lc_pycompat::round_ndigits(load - library, 4).into();
        Ok((
            json!({
                "case": scenario.case, "device": settings.device, "threads": settings.threads,
                "mode": "M1", "language": scenario.language, "phases_seconds": *phases,
                "audio_seconds": audio_seconds, "processing_seconds": seconds, "rtf": seconds / audio_seconds,
                "windows": trace.windows, "asr_calls": trace.inference_calls,
            }),
            warm,
            processed,
        ))
    })();
    let closed = recognizer.close();
    let report = result?;
    closed?;
    Ok(report)
}
