use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use lc_asr_audio_file::AudioDecoder;
use lc_asr_core::{
    AsrError, AudioData, AudioSource, Cancellation, EngineState, EngineStatus, EventStream,
    FileDecoder, FileProgress, LiveRecognizer, Recognition, RecognitionEngine, RecognitionResult,
    Result, SAMPLE_RATE, Segment, SentenceGrouper, StartupObserver, StartupState, StartupTimer,
    Timing, TranscriptionResult, WindowRecognizer, WindowSegmenter, normalize_language,
};
use lc_asr_text::SemanticGrouper;
use lc_pycompat::round_ndigits;
use parking_lot::Mutex;

use crate::{PCMStream, StreamOptions};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecognizerOptions {
    pub max_inflight: usize,
    pub chunk_seconds: f64,
    pub semantic_seconds: f64,
}

impl Default for RecognizerOptions {
    fn default() -> Self {
        Self {
            max_inflight: 2,
            chunk_seconds: 20.0,
            semantic_seconds: 60.0,
        }
    }
}

impl RecognizerOptions {
    pub fn validate(&self) -> Result<()> {
        if self.max_inflight == 0
            || [self.chunk_seconds, self.semantic_seconds]
                .into_iter()
                .any(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(AsrError::new(
                "invalid_options",
                "识别容量和分段时长必须为正数。",
            ));
        }
        if self.chunk_seconds < 0.1 {
            return Err(AsrError::new(
                "invalid_options",
                "文件识别窗口至少需要 0.1 秒。",
            ));
        }
        Ok(())
    }
}

/// Exact decoder position. Rounded transcript timestamps are display-only.
#[derive(Clone, Copy, Default, Debug)]
pub struct FileCursor {
    pub chunks: u64,
    pub end_seconds: f64,
}

pub type FileProgressCallback<'a> = dyn FnMut(FileProgress) -> Result<()> + 'a;

/// Accept a context-conditioned transcript or request a second decode
/// without the prompt. Implemented by the caller, local to one session.
pub type ContextFilter = dyn Fn(&str) -> bool + Send + Sync;
pub type PromptChange = dyn Fn(&str, &str) + Send + Sync;

/// Captured together before a decode, including any unprompted retry.
#[derive(Default, Clone)]
pub struct WindowContext {
    pub context: String,
    pub filter: Option<Arc<ContextFilter>>,
}

/// Resolve a window's decoding options. The provider owns any revision pinning.
pub type WindowContexts = dyn Fn(u64) -> WindowContext + Send + Sync;

/// A conditional prompt always starts with an unprompted transcript. Only
/// allow a second decode when that transcript passes the supplied predicate.
/// The original is retained if the prompted pass fails its acceptance test.
#[derive(Default, Clone)]
pub struct WindowPlan {
    /// Conditional prompts are evaluated only for the final revision.
    pub final_only: bool,
    pub prompt: WindowContext,
    pub when: Option<Arc<ContextFilter>>,
    /// Report only an accepted change. Nothing from a rejected prompt is retained.
    pub changed: Option<Arc<PromptChange>>,
}

pub type WindowPlans = dyn Fn(u64) -> WindowPlan + Send + Sync;

impl WindowPlan {
    pub fn unconditional(contexts: Arc<WindowContexts>) -> Arc<WindowPlans> {
        Arc::new(move |id| Self {
            prompt: contexts(id),
            final_only: false,
            when: None,
            changed: None,
        })
    }

    /// Never feed a conditional prompt to an adapter without a first pass.
    pub fn without_conditions(plans: Arc<WindowPlans>) -> Arc<WindowContexts> {
        Arc::new(move |id| {
            let plan = plans(id);
            if plan.when.is_some() {
                WindowContext::default()
            } else {
                plan.prompt
            }
        })
    }
}

/// One inference path shared by live windows and sequential file chunks.
pub struct Recognizer {
    engine: Arc<dyn RecognitionEngine>,
    decoder: Arc<dyn FileDecoder>,
    options: RecognizerOptions,
    inflight: Arc<AtomicUsize>,
    context_filter: Option<Arc<ContextFilter>>,
    contexts: Option<Arc<WindowPlans>>,
    // This is also the inference lock. The warmup flag is only accessed under it.
    warmed: Arc<Mutex<bool>>,
}

impl Recognizer {
    pub fn new(
        engine: Arc<dyn RecognitionEngine>,
        decoder: Option<Arc<dyn FileDecoder>>,
        options: RecognizerOptions,
    ) -> Result<Self> {
        options.validate()?;
        Ok(Self {
            engine,
            decoder: decoder.unwrap_or_else(|| Arc::new(AudioDecoder::default())),
            options,
            inflight: Arc::default(),
            context_filter: None,
            contexts: None,
            warmed: Arc::default(),
        })
    }

    /// Share the engine and its queue with a short-lived recognition task.
    /// Dropping this handle also releases its filter and captured words.
    pub fn for_session(self: &Arc<Self>, filter: Option<Arc<ContextFilter>>) -> Arc<Self> {
        self.for_windows(filter, None)
    }

    /// Dynamic contexts are consulted only by PCM streams and file windows.
    /// Explicit single-shot recognition retains its caller-supplied context.
    pub fn for_windows(
        self: &Arc<Self>,
        filter: Option<Arc<ContextFilter>>,
        contexts: Option<Arc<WindowContexts>>,
    ) -> Arc<Self> {
        self.for_plans(filter, contexts.map(WindowPlan::unconditional))
    }

    pub fn for_plans(
        self: &Arc<Self>,
        filter: Option<Arc<ContextFilter>>,
        contexts: Option<Arc<WindowPlans>>,
    ) -> Arc<Self> {
        if filter.is_none()
            && self.context_filter.is_none()
            && contexts.is_none()
            && self.contexts.is_none()
        {
            return self.clone();
        }
        Arc::new(Self {
            engine: self.engine.clone(),
            decoder: self.decoder.clone(),
            options: self.options,
            inflight: self.inflight.clone(),
            context_filter: filter,
            contexts,
            warmed: self.warmed.clone(),
        })
    }

    pub fn options(&self) -> &RecognizerOptions {
        &self.options
    }

    fn admit(&self) -> Result<Admission<'_>> {
        self.inflight
            .try_update(Ordering::Acquire, Ordering::Relaxed, |active| {
                (active < self.options.max_inflight).then(|| active + 1)
            })
            .map_err(|_| AsrError::new("server_busy", "识别队列已满，请稍后重试。"))?;
        Ok(Admission(&self.inflight))
    }

    pub fn prepare(&self, observer: Option<&StartupObserver<'_>>) -> Result<()> {
        let timer = StartupTimer::new(observer);
        timer.phase("recognizer_prepare", || {
            let _admission = self.admit()?;
            let mut warmed =
                timer.phase("recognizer_queue", || Ok::<_, AsrError>(self.warmed.lock()))?;
            timer.phase("engine_load", || self.engine.load())?;
            if *warmed {
                timer.emit("warmup", StartupState::Reused, 0.0);
            } else {
                timer.phase("warmup", || self.engine.warmup())?;
                *warmed = true;
            }
            Ok(())
        })
    }

    fn infer(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
        cancel: Option<&dyn Cancellation>,
        id: Option<(u64, bool)>,
    ) -> Result<(Recognition, Timing)> {
        let window = id.and_then(|(id, final_)| self.contexts.as_ref().map(|resolve| {
            let plan=resolve(id);
            if !final_ && plan.final_only { WindowPlan::default() } else { plan }
        }));
        let (context, filter, when) = match window.as_ref() {
            Some(plan) => (
                plan.prompt.context.as_str(),
                plan.prompt.filter.as_deref(),
                plan.when.as_deref(),
            ),
            None => (context, self.context_filter.as_deref(), None),
        };
        let mut timing = Timing::default();
        if audio.is_silent() {
            return Ok((
                Recognition {
                    text: String::new(),
                    language: "unknown".into(),
                },
                timing,
            ));
        }
        let queued = Instant::now();
        let _lock = self.warmed.lock();
        timing.queue_seconds = queued.elapsed().as_secs_f64();
        if cancel.is_some_and(Cancellation::is_set) {
            return Err(AsrError::new("cancelled", "已取消识别。"));
        }
        let loading = Instant::now();
        let was_ready = self.engine.status().state == EngineState::Ready;
        self.engine.load()?;
        if !was_ready {
            timing.load_seconds = loading.elapsed().as_secs_f64();
        }
        let started = Instant::now();
        let first = if when.is_some() { "" } else { context };
        let mut recognition = self.engine.recognize(audio, language, first)?;
        let retry = !context.is_empty()
            && match when {
                Some(matches) => matches(&recognition.text),
                None => filter.is_some_and(|accept| !accept(&recognition.text)),
            };
        if retry {
            if cancel.is_some_and(Cancellation::is_set) {
                return Err(AsrError::new("cancelled", "已取消识别。"));
            }
            let next = self.engine.recognize(
                audio,
                language,
                if when.is_some() { context } else { "" },
            )?;
            if when.is_none() || filter.is_none_or(|accept| accept(&next.text)) {
                if when.is_some()
                    && recognition.text != next.text
                    && let Some(report) = window.as_ref().and_then(|plan| plan.changed.as_ref())
                {
                    report(&recognition.text, &next.text);
                }
                recognition = next;
            }
        }
        timing.inference_seconds = started.elapsed().as_secs_f64();
        Ok((recognition, timing))
    }

    fn result(
        &self,
        recognition: Recognition,
        normalized: Option<&str>,
        duration: f64,
        silent: bool,
        timing: Timing,
        started: Instant,
    ) -> RecognitionResult {
        let status = self.status();
        RecognitionResult {
            text: recognition.text,
            language: recognition.language,
            language_mode: if normalized.is_some() { "hint" } else { "auto" }.into(),
            duration_seconds: round_ndigits(duration, 4),
            silent,
            model: status.model_id,
            backend: status.backend,
            device: status.device,
            dtype: status.dtype,
            timing: Timing {
                decode_seconds: round_ndigits(timing.decode_seconds, 4),
                queue_seconds: round_ndigits(timing.queue_seconds, 4),
                load_seconds: round_ndigits(timing.load_seconds, 4),
                inference_seconds: round_ndigits(timing.inference_seconds, 4),
                total_seconds: round_ndigits(started.elapsed().as_secs_f64(), 4),
                rtf: if duration != 0.0 {
                    round_ndigits(timing.inference_seconds / duration, 4)
                } else {
                    0.0
                },
            },
            warnings: Vec::new(),
        }
    }

    pub fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<RecognitionResult> {
        self.recognize_inner(audio, language, context, None)
    }

    fn recognize_inner(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
        id: Option<(u64, bool)>,
    ) -> Result<RecognitionResult> {
        if audio.sample_rate() != SAMPLE_RATE {
            return Err(AsrError::new(
                "invalid_audio",
                "识别 API 接收 16 kHz 单声道音频。",
            ));
        }
        let normalized = normalize_language(language)?;
        let started = Instant::now();
        let _admission = self.admit()?;
        let (recognition, timing) = self.infer(audio, normalized, context, None, id)?;
        Ok(self.result(
            recognition,
            normalized,
            audio.duration_seconds(),
            audio.is_silent(),
            timing,
            started,
        ))
    }

    /// Transcribe bounded chunks using the default or explicitly supplied decoder.
    pub fn transcribe_file(
        &self,
        source: AudioSource<'_>,
        language: Option<&str>,
        context: &str,
        on_segment: Option<&mut FileProgressCallback<'_>>,
        cancel: Option<&dyn Cancellation>,
        grouper: Option<&mut dyn SentenceGrouper>,
    ) -> Result<TranscriptionResult> {
        self.transcribe_file_from(
            source,
            language,
            context,
            on_segment,
            cancel,
            grouper,
            FileCursor::default(),
        )
    }

    /// Replay decoder windows only. This preserves silence cuts, FLAC buffering
    /// and resampling. Returned segments describe the suffix, with absolute IDs.
    #[allow(clippy::too_many_arguments)]
    pub fn transcribe_file_from(
        &self,
        source: AudioSource<'_>,
        language: Option<&str>,
        context: &str,
        on_segment: Option<&mut FileProgressCallback<'_>>,
        cancel: Option<&dyn Cancellation>,
        grouper: Option<&mut dyn SentenceGrouper>,
        cursor: FileCursor,
    ) -> Result<TranscriptionResult> {
        self.transcribe_file_turns(
            source, language, context, on_segment, cancel, grouper, cursor, None,
        )
    }

    /// Optional, per-task turn analysis. Without it decoder windows, grouping
    /// and the file cursor are identical to transcribe_file_from.
    #[allow(clippy::too_many_arguments)]
    pub fn transcribe_file_turns(
        &self,
        source: AudioSource<'_>,
        language: Option<&str>,
        context: &str,
        mut on_segment: Option<&mut FileProgressCallback<'_>>,
        cancel: Option<&dyn Cancellation>,
        grouper: Option<&mut dyn SentenceGrouper>,
        cursor: FileCursor,
        turns: Option<&lc_asr_core::TurnObserver>,
    ) -> Result<TranscriptionResult> {
        let normalized = normalize_language(language)?;
        let started = Instant::now();
        let mut segments = Vec::new();
        let mut sections = Vec::new();
        let mut default_grouper = SemanticGrouper::new(self.options.semantic_seconds);
        let grouper = grouper.unwrap_or(&mut default_grouper);
        let mut timing = Timing::default();
        let mut silent = true;
        let mut detected = "unknown".to_owned();
        let mut duration = 0.0;
        let mut skipped = 0;
        let mismatch = || {
            AsrError::new(
                "invalid_checkpoint",
                "原文件的分段与断点不一致，已停止续写。",
            )
        };
        let _admission = self.admit()?;
        // Reconstruct the source for the iterator's borrow of the decoder.
        let chunk_seconds = self.options.chunk_seconds;
        let mut iterator = match source {
            AudioSource::Path(path) => self.decoder.chunks(AudioSource::Path(path), chunk_seconds),
            AudioSource::Reader(reader) => self
                .decoder
                .chunks(AudioSource::Reader(reader), chunk_seconds),
        };
        if turns.is_some() {
            iterator = crate::turns::turns(iterator, chunk_seconds);
        }
        loop {
            if cancel.is_some_and(Cancellation::is_set) {
                return Err(AsrError::new(
                    "cancelled",
                    "已取消识别，当前片段结束后停止。",
                ));
            }
            let decoding = Instant::now();
            let Some(chunk) = iterator.next() else {
                if skipped != cursor.chunks || (skipped > 0 && segments.is_empty()) {
                    return Err(mismatch());
                }
                break;
            };
            let chunk = chunk?;
            timing.decode_seconds += decoding.elapsed().as_secs_f64();
            if skipped < cursor.chunks {
                if chunk.start != duration || chunk.boundary == "end" {
                    return Err(mismatch());
                }
                if let Some(observe) = turns {
                    observe(skipped, chunk.audio.samples(), true);
                }
                skipped += 1;
                duration = chunk.end;
                continue;
            }
            if segments.is_empty()
                && (duration != cursor.end_seconds || skipped > 0 && chunk.start != duration)
            {
                return Err(mismatch());
            }
            let id = cursor.chunks + segments.len() as u64;
            let (recognition, chunk_timing) =
                self.infer(&chunk.audio, normalized, context, cancel, Some((id,true)))?;
            timing.queue_seconds += chunk_timing.queue_seconds;
            timing.load_seconds += chunk_timing.load_seconds;
            timing.inference_seconds += chunk_timing.inference_seconds;
            duration = chunk.end;
            silent &= chunk.audio.is_silent();
            if !chunk.audio.is_silent() {
                detected.clone_from(&recognition.language);
            }
            let final_chunk = chunk.boundary == "end";
            let segment = Segment {
                language: recognition.language,
                boundary: chunk.boundary,
                ..Segment::new(
                    id,
                    round_ndigits(chunk.start, 4),
                    round_ndigits(chunk.end, 4),
                    recognition.text,
                )
            };
            if let Some(observe) = turns {
                observe(segment.id, chunk.audio.samples(), false);
            }
            segments.push(segment.clone());
            let mut completed = grouper.add(segment.clone());
            if turns.is_some() {
                completed.extend(grouper.flush());
            }
            if let Some(callback) = on_segment.as_deref_mut() {
                sections.extend(completed.iter().cloned());
                callback(FileProgress {
                    processed_seconds: duration,
                    chunks_completed: cursor.chunks + segments.len() as u64,
                    segment,
                    semantic_sections: completed,
                })?;
            } else {
                sections.extend(completed);
            }
            // A stop arriving during the final inference cannot revoke an
            // already committed end-of-file window. Flush its semantic tail.
            if final_chunk {
                break;
            }
        }
        drop(iterator);
        sections.extend(grouper.flush());
        let text = sections
            .iter()
            .map(|section| section.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let recognition = self.result(
            Recognition {
                text,
                language: detected,
            },
            normalized,
            duration,
            silent,
            timing,
            started,
        );
        Ok(TranscriptionResult {
            recognition,
            chunks_completed: cursor.chunks + segments.len() as u64,
            segments,
            semantic_sections: sections,
        })
    }

    pub fn create_stream(
        &self,
        language: Option<&str>,
        context: &str,
        options: Option<StreamOptions>,
        segmenter: Option<Box<dyn WindowSegmenter>>,
        grouper: Option<Box<dyn SentenceGrouper>>,
    ) -> Result<PCMStream<'_>> {
        PCMStream::new(
            self,
            language,
            context,
            options.unwrap_or(StreamOptions {
                semantic_seconds: self.options.semantic_seconds,
                ..StreamOptions::default()
            }),
            segmenter,
            grouper,
        )
    }

    pub fn status(&self) -> EngineStatus {
        self.engine.status()
    }

    pub fn close(&self) -> Result<()> {
        let mut warmed = self.warmed.lock();
        self.engine.close()?;
        *warmed = false;
        Ok(())
    }
}

impl WindowRecognizer for Recognizer {
    fn recognize_revision(&self,id:u64,final_:bool,audio:&AudioData,language:Option<&str>,context:&str)->Result<RecognitionResult>{
        self.recognize_inner(audio,language,context,Some((id,final_)))
    }

    fn recognize_window(
        &self,
        id: u64,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<RecognitionResult> {
        self.recognize_inner(audio, language, context, Some((id,true)))
    }

    fn recognize(
        &self,
        audio: &AudioData,
        language: Option<&str>,
        context: &str,
    ) -> Result<RecognitionResult> {
        self.recognize(audio, language, context)
    }
}

impl LiveRecognizer for Recognizer {
    fn prepare(&self, observer: Option<&StartupObserver<'_>>) -> Result<()> {
        self.prepare(observer)
    }

    fn create_stream(
        &self,
        language: Option<&str>,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>> {
        self.create_stream_with_context(language, "", segmenter)
    }

    fn create_stream_with_context(
        &self,
        language: Option<&str>,
        context: &str,
        segmenter: Box<dyn WindowSegmenter>,
    ) -> Result<Box<dyn EventStream + '_>> {
        Ok(Box::new(self.create_stream(
            language,
            context,
            None,
            Some(segmenter),
            None,
        )?))
    }
}

struct Admission<'a>(&'a AtomicUsize);

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}
