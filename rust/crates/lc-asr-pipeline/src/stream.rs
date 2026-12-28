use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use lc_asr_core::{
    AsrError, AudioData, EventStream, Result, SAMPLE_RATE, Segment, Sentence, SentenceGrouper,
    StreamEvent, StreamEventKind, Window, WindowRecognizer, WindowSegmenter, normalize_language,
    validated_pcm,
};
use lc_asr_segment::EnergySegmenter;
use lc_asr_text::SemanticGrouper;
use lc_pycompat::{round_half_even_i64, round_ndigits};

const FRAME: usize = 1600;
const RATE: f64 = SAMPLE_RATE as f64;
pub const MIN_WINDOW_SECONDS: f64 = 0.1;

enum RecognizerRef<'a> {
    Borrowed(&'a dyn WindowRecognizer),
    Shared(Arc<dyn WindowRecognizer>),
}

type WindowObserver<'a> = dyn FnMut(&Window, usize, usize, bool) + Send + 'a;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamOptions {
    pub threshold: f64,
    pub silence_seconds: f64,
    pub max_segment_seconds: f64,
    pub update_seconds: f64,
    pub semantic_seconds: f64,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            threshold: 0.003,
            silence_seconds: 0.6,
            max_segment_seconds: 8.0,
            update_seconds: 1.0,
            semantic_seconds: 60.0,
        }
    }
}

impl StreamOptions {
    pub fn validate(&self) -> Result<()> {
        if [
            self.threshold,
            self.silence_seconds,
            self.max_segment_seconds,
            self.update_seconds,
            self.semantic_seconds,
        ]
        .into_iter()
        .any(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(AsrError::new("invalid_options", "分段参数必须是有限正数。"));
        }
        if self.max_segment_seconds < MIN_WINDOW_SECONDS {
            return Err(AsrError::new(
                "invalid_options",
                "流识别窗口至少需要 0.1 秒。",
            ));
        }
        Ok(())
    }
}

/// Independent, synchronous session on a zero-based 16 kHz sample timeline.
pub struct PCMStream<'a> {
    recognizer: RecognizerRef<'a>,
    window_observer: Option<Box<WindowObserver<'a>>>,
    turns: Option<Arc<lc_asr_core::TurnObserver>>,
    language: Option<String>,
    context: String,
    segmenter: Box<dyn WindowSegmenter>,
    grouper: Box<dyn SentenceGrouper>,
    audio: VecDeque<f32>,
    retained_start: usize,
    pending: Vec<f32>,
    processed: usize,
    received: usize,
    revision: u64,
    closed: bool,
    busy: bool,
}

impl<'a> PCMStream<'a> {
    pub fn new(
        recognizer: &'a dyn WindowRecognizer,
        language: Option<&str>,
        context: &str,
        options: StreamOptions,
        segmenter: Option<Box<dyn WindowSegmenter>>,
        grouper: Option<Box<dyn SentenceGrouper>>,
    ) -> Result<Self> {
        Self::build(
            RecognizerRef::Borrowed(recognizer),
            language,
            context,
            options,
            segmenter,
            grouper,
        )
    }

    pub fn from_shared(
        recognizer: Arc<dyn WindowRecognizer>,
        language: Option<&str>,
        context: &str,
        options: StreamOptions,
        segmenter: Option<Box<dyn WindowSegmenter>>,
        grouper: Option<Box<dyn SentenceGrouper>>,
    ) -> Result<Self> {
        Self::build(
            RecognizerRef::Shared(recognizer),
            language,
            context,
            options,
            segmenter,
            grouper,
        )
    }

    fn build(
        recognizer: RecognizerRef<'a>,
        language: Option<&str>,
        context: &str,
        options: StreamOptions,
        mut segmenter: Option<Box<dyn WindowSegmenter>>,
        grouper: Option<Box<dyn SentenceGrouper>>,
    ) -> Result<Self> {
        if let Err(error) = normalize_language(language).and_then(|_| options.validate()) {
            if let Some(segmenter) = &mut segmenter {
                let _ = segmenter.close();
            }
            return Err(error);
        }
        let segmenter = match segmenter {
            Some(segmenter) => segmenter,
            None => Box::new(EnergySegmenter::new(
                options.threshold,
                options.silence_seconds,
                options.max_segment_seconds,
                options.update_seconds,
            )?),
        };
        Ok(Self {
            recognizer,
            window_observer: None,
            turns: None,
            language: language.map(str::to_owned),
            context: context.into(),
            segmenter,
            grouper: grouper
                .unwrap_or_else(|| Box::new(SemanticGrouper::new(options.semantic_seconds))),
            audio: VecDeque::new(),
            retained_start: 0,
            pending: Vec::with_capacity(FRAME),
            processed: 0,
            received: 0,
            revision: 0,
            closed: false,
            busy: false,
        })
    }

    /// Observe each accepted window before recognition, with absolute sample bounds
    /// and the audio's silence flag. The end sample is exclusive.
    pub fn with_window_observer(
        mut self,
        observer: impl FnMut(&Window, usize, usize, bool) + Send + 'a,
    ) -> Self {
        self.window_observer = Some(Box::new(observer));
        self
    }

    pub fn duration_seconds(&self) -> f64 {
        self.received as f64 / RATE
    }

    pub fn buffered_seconds(&self) -> f64 {
        (self.audio.len() + self.pending.len()) as f64 / RATE
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn feed(&mut self, samples: &[f32], emit_partial: bool) -> Result<Vec<StreamEvent>> {
        if self.closed {
            return Err(AsrError::new("stream_closed", "增量会话已经结束。"));
        }
        let mut samples = validated_pcm(samples, true)?;
        self.exclusive(|stream| {
            stream.received += samples.len();
            let mut events = Vec::new();
            while !samples.is_empty() {
                let count = (FRAME - stream.pending.len()).min(samples.len());
                let (part, rest) = samples.split_at(count);
                stream.pending.extend_from_slice(part);
                samples = rest;
                if stream.pending.len() == FRAME {
                    let mut frame = std::mem::take(&mut stream.pending);
                    let result = stream.frame(&frame, emit_partial, &mut events);
                    frame.clear();
                    stream.pending = frame;
                    result?;
                }
            }
            Ok(events)
        })
    }

    pub fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        self.exclusive(|stream| {
            let mut events = Vec::new();
            if stream.closed {
                return Ok(events);
            }
            if !stream.pending.is_empty() {
                let tail = std::mem::take(&mut stream.pending);
                stream.frame(&tail, false, &mut events)?;
            }
            if let Some(window) = stream.segmenter.try_flush(stream.processed as f64 / RATE)? {
                stream.recognize(window, &mut events)?;
            }
            events.extend(stream.grouper.flush().into_iter().map(sentence_event));
            stream.closed = true;
            stream.audio = VecDeque::new();
            stream.segmenter.close()?;
            Ok(events)
        })
    }

    pub fn cancel(&mut self) -> Result<()> {
        self.exclusive(Self::discard)
    }

    fn exclusive<T>(&mut self, operation: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.busy {
            return Err(AsrError::new(
                "stream_busy",
                "请先完整消费上一批事件，再继续操作会话。",
            ));
        }
        self.busy = true;
        let mut guard = StreamOperation {
            stream: self,
            completed: false,
        };
        let result = operation(guard.stream);
        guard.completed = result.is_ok();
        result
    }

    fn discard(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.audio = VecDeque::new();
        self.pending = Vec::new();
        let result = self.segmenter.close();
        self.grouper.flush();
        result
    }

    fn discard_on_drop(&mut self) {
        if self.closed {
            return;
        }
        if std::thread::panicking() {
            // A caller-supplied close or flush must preserve the original panic.
            let _ = catch_unwind(AssertUnwindSafe(|| self.discard()));
        } else {
            let _ = self.discard();
        }
    }

    fn window_audio(&self, start: f64, end: f64) -> Result<(AudioData, usize, usize)> {
        let begin = round_half_even_i64(start * RATE);
        let stop = round_half_even_i64(end * RATE);
        if !start.is_finite()
            || !end.is_finite()
            || begin < self.retained_start as i64
            || stop > self.processed as i64
            || stop <= begin
        {
            return Err(AsrError::new(
                "invalid_audio_window",
                "分段器请求了已释放或尚未输入的音频。",
            ));
        }
        let start = begin as usize - self.retained_start;
        let end = stop as usize - self.retained_start;
        let audio = AudioData::from_pcm16k(
            self.audio.range(start..end).copied().collect::<Vec<_>>(),
            None,
        )?;
        Ok((audio, begin as usize, stop as usize))
    }

    fn recognize(&mut self, window: Window, events: &mut Vec<StreamEvent>) -> Result<()> {
        if window.end - window.start < MIN_WINDOW_SECONDS - 1e-6 {
            return Ok(());
        }
        let (audio, start, end) = self.window_audio(window.start, window.end)?;
        if let Some(observer) = &mut self.window_observer {
            observer(&window, start, end, audio.is_silent());
        }
        let recognizer = match &self.recognizer {
            RecognizerRef::Borrowed(recognizer) => *recognizer,
            RecognizerRef::Shared(recognizer) => recognizer.as_ref(),
        };
        let result = recognizer.recognize_revision(
            window.segment_id,
            window.final_,
            &audio,
            self.language.as_deref(),
            &self.context,
        )?;
        self.revision += 1;
        let segment = Segment {
            id: window.segment_id,
            start_seconds: round_ndigits(window.start, 4),
            end_seconds: round_ndigits(window.end, 4),
            text: result.text,
            language: result.language,
            final_: window.final_,
            boundary: window.boundary,
            revision: self.revision,
            inference_seconds: result.timing.inference_seconds,
        };
        if window.final_ {
            if let Some(turns) = &self.turns {
                turns(segment.id, audio.samples(), false);
            }
            events.push(StreamEvent {
                kind: StreamEventKind::Final,
                segment: Some(segment.clone()),
                sentence: None,
            });
            events.extend(self.grouper.add(segment).into_iter().map(sentence_event));
            if self.turns.is_some() {
                events.extend(self.grouper.flush().into_iter().map(sentence_event));
            }
        } else {
            events.push(StreamEvent {
                kind: StreamEventKind::Partial,
                segment: Some(segment),
                sentence: None,
            });
        }
        Ok(())
    }

    fn frame(
        &mut self,
        samples: &[f32],
        emit_partial: bool,
        events: &mut Vec<StreamEvent>,
    ) -> Result<()> {
        self.audio.extend(samples);
        let windows = self.segmenter.feed(samples, self.processed as f64 / RATE)?;
        self.processed += samples.len();
        for window in windows {
            self.recognize(window, events)?;
        }
        if emit_partial && let Some(window) = self.segmenter.partial(self.processed as f64 / RATE) {
            self.recognize(window, events)?;
        }
        let before = self.segmenter.start().map_or_else(
            || {
                (self.processed as i64).saturating_sub(round_half_even_i64(
                    self.segmenter.lookback_seconds() * RATE,
                ))
            },
            |start| round_half_even_i64(start * RATE),
        );
        let before = (before.max(0) as usize).min(self.processed);
        let discard = before.saturating_sub(self.retained_start);
        self.audio.drain(..discard);
        self.retained_start += discard;
        Ok(())
    }
}

struct StreamOperation<'stream, 'recognizer> {
    stream: &'stream mut PCMStream<'recognizer>,
    completed: bool,
}

impl Drop for StreamOperation<'_, '_> {
    fn drop(&mut self) {
        self.stream.busy = false;
        if !self.completed {
            self.stream.discard_on_drop();
        }
    }
}

impl Drop for PCMStream<'_> {
    fn drop(&mut self) {
        self.discard_on_drop();
    }
}

impl EventStream for PCMStream<'_> {
    fn observe_turns(&mut self, observer: Arc<lc_asr_core::TurnObserver>) {
        self.segmenter.prefer_pauses();
        self.turns = Some(observer);
    }

    fn feed(&mut self, samples: &[f32], emit_partial: bool) -> Result<Vec<StreamEvent>> {
        self.feed(samples, emit_partial)
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        self.finish()
    }

    fn cancel(&mut self) -> Result<()> {
        self.cancel()
    }

    fn closed(&self) -> bool {
        self.closed()
    }
}

fn sentence_event(sentence: Sentence) -> StreamEvent {
    StreamEvent {
        kind: StreamEventKind::Sentence,
        segment: None,
        sentence: Some(sentence),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use lc_asr_core::{RecognitionResult, Timing};

    use super::*;

    struct Echo;

    impl WindowRecognizer for Echo {
        fn recognize(
            &self,
            audio: &AudioData,
            _: Option<&str>,
            _: &str,
        ) -> Result<RecognitionResult> {
            Ok(RecognitionResult {
                text: "test".into(),
                language: "unknown".into(),
                language_mode: "auto".into(),
                duration_seconds: audio.duration_seconds(),
                silent: audio.is_silent(),
                model: "test".into(),
                backend: "test".into(),
                device: None,
                dtype: None,
                timing: Timing::default(),
                warnings: Vec::new(),
            })
        }
    }

    #[test]
    fn reentrant_feed_returns_stream_busy_without_changing_input() {
        let mut stream =
            PCMStream::new(&Echo, None, "", StreamOptions::default(), None, None).unwrap();
        stream
            .exclusive(|stream| {
                assert_eq!(
                    stream.feed(&[0.1; FRAME], true).unwrap_err(),
                    AsrError::new("stream_busy", "请先完整消费上一批事件，再继续操作会话。")
                );
                assert_eq!(stream.duration_seconds(), 0.0);
                Ok(())
            })
            .unwrap();
        assert!(!stream.closed());
        stream.feed(&[0.1; FRAME], true).unwrap();
        assert_eq!(stream.duration_seconds(), 0.1);
    }

    #[test]
    fn panic_during_feed_discards_stream_and_releases_busy() {
        struct PanickingSegmenter(Arc<AtomicUsize>);
        impl WindowSegmenter for PanickingSegmenter {
            fn start(&self) -> Option<f64> {
                None
            }
            fn feed(&mut self, _: &[f32], _: f64) -> Result<Vec<Window>> {
                panic!("segmenter failed");
            }
            fn partial(&mut self, _: f64) -> Option<Window> {
                None
            }
            fn flush(&mut self, _: f64) -> Option<Window> {
                None
            }
            fn close(&mut self) -> Result<()> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        }

        let closes = Arc::new(AtomicUsize::new(0));
        let mut stream = PCMStream::new(
            &Echo,
            None,
            "",
            StreamOptions::default(),
            Some(Box::new(PanickingSegmenter(closes.clone()))),
            None,
        )
        .unwrap();
        let panic =
            catch_unwind(AssertUnwindSafe(|| stream.feed(&[0.1; FRAME], true))).unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"segmenter failed"));
        assert!(!stream.busy);
        assert!(stream.closed());
        assert_eq!(stream.buffered_seconds(), 0.0);
        assert!(stream.finish().unwrap().is_empty());
        drop(stream);
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn dropping_pcm_stream_during_unwind_preserves_the_original_panic() {
        const CHILD: &str = "LC_PCM_STREAM_UNWIND_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // A regression aborts during double unwind. Keep it out of the test harness.
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "--nocapture",
                    "stream::tests::dropping_pcm_stream_during_unwind_preserves_the_original_panic",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "child exited with {}\n{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }

        struct PanickingClose(Arc<AtomicUsize>);
        impl WindowSegmenter for PanickingClose {
            fn start(&self) -> Option<f64> {
                None
            }
            fn feed(&mut self, _: &[f32], _: f64) -> Result<Vec<Window>> {
                Ok(Vec::new())
            }
            fn partial(&mut self, _: f64) -> Option<Window> {
                None
            }
            fn flush(&mut self, _: f64) -> Option<Window> {
                None
            }
            fn close(&mut self) -> Result<()> {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("segmenter close failed");
            }
        }

        let closes = Arc::new(AtomicUsize::new(0));
        let panic = catch_unwind(|| {
            let _stream = PCMStream::new(
                &Echo,
                None,
                "",
                StreamOptions::default(),
                Some(Box::new(PanickingClose(closes.clone()))),
                None,
            )
            .unwrap();
            panic!("caller failed");
        })
        .unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"caller failed"));
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn failed_segmenter_close_is_terminal() {
        struct FailingClose(Arc<AtomicUsize>);
        impl WindowSegmenter for FailingClose {
            fn start(&self) -> Option<f64> {
                None
            }
            fn feed(&mut self, _: &[f32], _: f64) -> Result<Vec<Window>> {
                Ok(Vec::new())
            }
            fn partial(&mut self, _: f64) -> Option<Window> {
                None
            }
            fn flush(&mut self, _: f64) -> Option<Window> {
                None
            }
            fn close(&mut self) -> Result<()> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(AsrError::new("close", "segmenter close failed"))
            }
        }

        let closes = Arc::new(AtomicUsize::new(0));
        let mut stream = PCMStream::new(
            &Echo, None, "", StreamOptions::default(),
            Some(Box::new(FailingClose(closes.clone()))), None,
        ).unwrap();
        assert_eq!(stream.finish().unwrap_err().code, "close");
        stream.cancel().unwrap();
        assert!(stream.finish().unwrap().is_empty());
        drop(stream);
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn window_uses_half_even_sample_bounds_and_short_window_tolerance() {
        let mut stream =
            PCMStream::new(&Echo, None, "", StreamOptions::default(), None, None).unwrap();
        stream.feed(&[0.1; FRAME * 2], false).unwrap();
        let audio = stream.window_audio(0.5 / RATE, 1600.5 / RATE).unwrap().0;
        assert_eq!(audio.samples().len(), 1600);
        let audio = stream.window_audio(1.5 / RATE, 1601.5 / RATE).unwrap().0;
        assert_eq!(audio.samples().len(), 1600);
        assert_eq!(
            stream.window_audio(0.0, 0.201).unwrap_err().code,
            "invalid_audio_window"
        );
        let mut events = Vec::new();
        stream
            .recognize(Window::new(0, 0.0, 0.1 - 2e-6, false), &mut events)
            .unwrap();
        assert!(events.is_empty());
        stream
            .recognize(Window::new(0, 0.0, 0.1 - 0.5e-6, false), &mut events)
            .unwrap();
        assert_eq!(events.len(), 1);
    }
}
