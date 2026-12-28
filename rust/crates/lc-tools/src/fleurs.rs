use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Instant;

use lc_asr_audio_file::AudioDecoder;
use lc_asr_core::{AudioData, AudioSource, SAMPLE_RATE};
use lc_asr_native::NativeQwenEngine;
use lc_asr_pipeline::{Recognizer, RecognizerOptions};
use serde_json::{Value, json};

use crate::{CliResult, args::Settings, matrix, runtime};

const SAMPLE_DIR: &str = "data/samples/fleurs";
const MAX_NEW_TOKENS: i32 = 512;

struct Sample<'a> {
    id: u64,
    language: &'a str,
    path: &'a str,
    relative: &'a Path,
}

impl<'a> Sample<'a> {
    fn from_json(row: &'a Value) -> CliResult<Self> {
        let id = row["id"].as_u64().ok_or("FLEURS id must be an integer")?;
        let language = row["language"]
            .as_str()
            .filter(|value| matches!(*value, "zh" | "en" | "ja"))
            .ok_or("FLEURS language must be zh, en or ja")?;
        let path = row["path"].as_str().ok_or("missing FLEURS path")?;
        let relative = Path::new(path)
            .strip_prefix(SAMPLE_DIR)
            .map_err(|_| format!("expected a WAV path under {SAMPLE_DIR}, got {path}"))?;
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
            || relative
                .extension()
                .is_none_or(|extension| extension != "wav")
        {
            return Err(format!("expected a WAV path under {SAMPLE_DIR}, got {path}").into());
        }
        Ok(Self {
            id,
            language,
            path,
            relative,
        })
    }
}

fn recognize_clip(
    recognizer: &Recognizer,
    audio_root: &Path,
    sample: &Sample<'_>,
) -> CliResult<(String, f64, f64)> {
    let path = audio_root.join(sample.relative).canonicalize()?;
    if !path.starts_with(audio_root) {
        return Err(format!(
            "FLEURS WAV resolves outside the sample directory: {}",
            sample.path
        )
        .into());
    }
    let decoder = AudioDecoder::default();
    let mut pcm = Vec::new();
    for chunk in decoder.chunks(
        AudioSource::Path(&path),
        RecognizerOptions::default().chunk_seconds,
    ) {
        pcm.extend(chunk?.audio.into_samples());
    }

    let seconds = pcm.len() as f64 / f64::from(SAMPLE_RATE);
    let started = Instant::now();
    let audio = AudioData::from_pcm16k(pcm, None)?;
    let result = recognizer.recognize(&audio, Some(sample.language), "")?;
    Ok((result.text, seconds, started.elapsed().as_secs_f64()))
}

pub fn run(settings: &Settings, corpus: Option<&Path>, out: &Path) -> CliResult<()> {
    let repository = matrix::root()?;
    let default_corpus = repository
        .with_file_name("LiveCaptions")
        .join("work/native-migration/corpus.json");
    let manifest: Value = serde_json::from_reader(File::open(corpus.unwrap_or(&default_corpus))?)?;
    let revision = manifest["revision"]
        .as_str()
        .ok_or("missing FLEURS corpus revision")?;
    let samples = manifest["samples"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or("FLEURS corpus has no samples")?
        .iter()
        .map(Sample::from_json)
        .collect::<CliResult<Vec<_>>>()?;
    let audio_root = repository.join(SAMPLE_DIR).canonicalize()?;
    let mut options = runtime::native_options(settings);
    options.max_new_tokens = MAX_NEW_TOKENS;
    let engine = NativeQwenEngine::new(options)?;
    let recognizer = Recognizer::new(Arc::new(engine), None, RecognizerOptions::default())?;

    fs::create_dir_all(out)?;
    let mut records = BufWriter::new(File::create_new(out.join("samples.jsonl"))?);
    let result = (|| {
        let started = Instant::now();
        recognizer.prepare(None)?;
        let prepare_seconds = started.elapsed().as_secs_f64();
        let status = recognizer.status();
        let (_, _, first_real_inference_seconds) =
            recognize_clip(&recognizer, &audio_root, &samples[0])?;
        for sample in &samples {
            let (text, seconds, seconds_inference) =
                recognize_clip(&recognizer, &audio_root, sample)?;
            serde_json::to_writer(
                &mut records,
                &json!({
                    "id": sample.id,
                    "language": sample.language,
                    "path": sample.path,
                    "text": text,
                    "seconds": seconds,
                    "seconds_inference": seconds_inference,
                }),
            )?;
            records.write_all(b"\n")?;
            records.flush()?;
        }
        Ok::<_, Box<dyn std::error::Error>>(json!({
            "corpus_revision": revision,
            "sample_count": samples.len(),
            "prepare_seconds": prepare_seconds,
            "first_real_inference_seconds": first_real_inference_seconds,
            "device": settings.device,
            "resolved_device": status.device,
            "device_name": status.device_name,
            "threads": settings.threads,
            "decoding": "greedy",
            "max_new_tokens": MAX_NEW_TOKENS,
        }))
    })();
    let closed = recognizer.close();
    let summary = result?;
    closed?;
    let mut file = File::create_new(out.join("summary.json"))?;
    serde_json::to_writer_pretty(&mut file, &summary)?;
    writeln!(file)?;
    Ok(())
}
