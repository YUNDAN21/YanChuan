#![allow(dead_code)]
use lc_asr_audio_file::{AudioDecoder, AudioSource};
use lc_asr_core::{RecognitionEngine, WindowSegmenter};
use lc_asr_segment::{EndpointOptions, ModelSegmenter, SpeakerTracker};
use serde_json::{Value, json};
use std::{env, path::PathBuf, time::Instant};
mod cepstral;
#[cfg(baseline)]
#[path = "../../work/tauri/rc060/baseline/turns.rs"]
mod turns;
#[cfg(not(baseline))]
#[path = "../../rust/crates/lc-asr-pipeline/src/turns.rs"]
mod turns;
fn peak_mb() -> f64 {
    #[link(name = "psapi")]
    unsafe extern "system" {
        fn GetProcessMemoryInfo(process: isize, info: *mut usize, n: u32) -> i32;
    }
    let mut data = [0usize; 10];
    unsafe {
        GetProcessMemoryInfo(-1, data.as_mut_ptr(), 80);
    }
    data[1] as f64 / 1048576.
}
fn main() {
    let now = Instant::now();
    let mode = env::args().nth(1).unwrap();
    let file = PathBuf::from(env::args_os().nth(2).unwrap());
    let models = PathBuf::from(env::var_os("YAN_MODELS").unwrap_or_else(|| "models".into()));
    let dir = env::current_exe().unwrap().parent().unwrap().to_owned();
    let decoder = AudioDecoder::default();
    let input = decoder.chunks(AudioSource::Path(&file), 20.);
    let mut rows = Vec::<Value>::new();
    let mut tracker = SpeakerTracker::default();
    let mut costs = Vec::new();
    let mut emit = |start: f64, end: f64, samples: &[f32], reason: &str| {
        let speaker = tracker.observe(samples).unwrap_or(0);
        rows.push(json!({"start":start,"end":end,"speaker":speaker,"uncertain":speaker==0,"change":reason=="speaker_change"}));
    };
    if mode == "text" || mode == "text-turns" {
        use lc_asr_native::{NativeQwenEngine, NativeQwenOptions};
        let engine = NativeQwenEngine::new(NativeQwenOptions::new(
            models.join("native/qwen3-asr-0.6b-q8_0.gguf"),
            dir.join("native/crispasr.dll"),
        ))
        .unwrap();
        engine.load().unwrap();
        let parts = if mode == "text-turns" {
            turns::turns(input, 20.)
        } else {
            input
        };
        for item in parts {
            let x = item.unwrap();
            let text = engine.recognize(&x.audio, None, "").unwrap().text;
            rows.push(json!({"start":x.start,"end":x.end,"text":text}))
        }
        engine.close().unwrap();
    } else if mode == "C" || mode.starts_with("live") {
        let mut pcm = vec![];
        for chunk in input {
            pcm.extend_from_slice(chunk.unwrap().audio.samples());
        }
        if mode == "C" {
            rows = cepstral::analyze(&pcm)
        } else {
            let lib = dir.join("onnxruntime.dll");
            let vad = lc_vad_silero::SileroVADModel::from_path(
                models.join("endpoint/silero_vad.onnx"),
                &lib,
            )
            .unwrap();
            let ep = std::sync::Arc::new(
                lc_endpoint_smart_turn::SmartTurnEndpoint::from_path(
                    models.join("endpoint/smart-turn-v3.2-cpu.onnx"),
                    &lib,
                )
                .unwrap(),
            );
            let mut seg = ModelSegmenter::new(
                Box::new(vad.create_detector()),
                ep,
                EndpointOptions::default(),
            )
            .unwrap();
            seg.prefer_pauses();
            for (i, block) in pcm.chunks(3200).enumerate() {
                let t = Instant::now();
                for x in seg.feed(block, i as f64 / 5.).unwrap() {
                    emit(
                        x.start,
                        x.end,
                        &pcm[(x.start * 16000.).round() as usize
                            ..(x.end * 16000.).round() as usize],
                        &x.boundary,
                    )
                }
                costs.push(t.elapsed().as_micros() as u64);
            }
            if let Some(x) = seg.flush(pcm.len() as f64 / 16000.) {
                emit(
                    x.start,
                    x.end,
                    &pcm[(x.start * 16000.).round() as usize..(x.end * 16000.).round() as usize],
                    &x.boundary,
                )
            }
        }
    } else {
        for x in turns::turns(input, 20.) {
            let x = x.unwrap();
            emit(x.start, x.end, x.audio.samples(), &x.boundary)
        }
    }
    println!(
        "{}",
        json!({"rows":rows,"ms":now.elapsed().as_secs_f64()*1000.,"mb":peak_mb(),"costs":costs})
    );
}
