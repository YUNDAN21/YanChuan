use std::collections::VecDeque;
use std::sync::Arc;

use lc_asr_core::{
    AsrError, EndpointDetector, Result, SpeechDetector, Window, WindowSegmenter, validated_pcm,
};
use lc_pycompat::round_half_even_i64;

use crate::RATE;

const EPSILON: f64 = 1e-9;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EndpointOptions {
    pub speech_threshold: f64,
    pub endpoint_threshold: f64,
    pub silence_seconds: f64,
    pub max_wait_seconds: f64,
    pub max_segment_seconds: f64,
    pub update_seconds: f64,
    pub pre_roll_seconds: f64,
    pub post_roll_seconds: f64,
}

impl Default for EndpointOptions {
    fn default() -> Self {
        Self {
            speech_threshold: 0.5,
            endpoint_threshold: 0.5,
            silence_seconds: 0.6,
            max_wait_seconds: 2.0,
            max_segment_seconds: 16.0,
            update_seconds: 1.0,
            pre_roll_seconds: 0.2,
            post_roll_seconds: 0.2,
        }
    }
}

impl EndpointOptions {
    pub fn validate(&self) -> Result<()> {
        if [
            self.speech_threshold,
            self.endpoint_threshold,
            self.silence_seconds,
            self.max_wait_seconds,
            self.max_segment_seconds,
            self.update_seconds,
            self.pre_roll_seconds,
            self.post_roll_seconds,
        ]
        .into_iter()
        .any(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(AsrError::new("invalid_options", "端点参数必须是有限正数。"));
        }
        if self.speech_threshold > 1.0 || self.endpoint_threshold > 1.0 {
            return Err(AsrError::new("invalid_options", "概率阈值必须在 (0, 1]。"));
        }
        if self.max_wait_seconds < self.silence_seconds {
            return Err(AsrError::new(
                "invalid_options",
                "最长静音等待不能短于候选停顿。",
            ));
        }
        if self.post_roll_seconds > self.silence_seconds || self.max_segment_seconds < 0.1 {
            return Err(AsrError::new(
                "invalid_options",
                "尾部保留不能超过候选停顿，段长至少为 0.1 秒。",
            ));
        }
        Ok(())
    }
}

/// One recurrent speech detector per stream, with a shareable endpoint detector.
pub struct ModelSegmenter {
    options: EndpointOptions,
    speech: Box<dyn SpeechDetector>,
    endpoint: Arc<dyn EndpointDetector>,
    frame_samples: usize,
    context_samples: usize,
    start: Option<f64>,
    segment_id: u64,
    last_voice: f64,
    last_update: f64,
    confirmed_end: f64,
    last_endpoint_probability: Option<f64>,
    endpoint_calls: usize,
    checked_pause: bool,
    turn_gap: Option<crate::TurnPause>,
    change_history: crate::speaker::ChangeHistory,
    received: usize,
    processed: usize,
    pending: Vec<f32>,
    history: VecDeque<f32>,
    closed: bool,
}

impl ModelSegmenter {
    pub fn new(
        speech: Box<dyn SpeechDetector>,
        endpoint: Arc<dyn EndpointDetector>,
        options: EndpointOptions,
    ) -> Result<Self> {
        options.validate()?;
        let frame_samples = speech.frame_samples();
        if !(1..=RATE as usize).contains(&frame_samples) {
            return Err(AsrError::new(
                "invalid_options",
                "人声检测帧长必须在 1–16000 样本之间。",
            ));
        }
        let context_samples = endpoint.context_samples();
        if context_samples == 0 {
            return Err(AsrError::new(
                "invalid_options",
                "端点上下文必须是正整数样本数。",
            ));
        }
        if options.pre_roll_seconds * RATE > context_samples as f64 {
            return Err(AsrError::new(
                "invalid_options",
                "前置音频不能超过端点模型上下文。",
            ));
        }
        Ok(Self {
            options,
            speech,
            endpoint,
            frame_samples,
            context_samples,
            start: None,
            segment_id: 0,
            last_voice: 0.0,
            last_update: 0.0,
            confirmed_end: 0.0,
            last_endpoint_probability: None,
            endpoint_calls: 0,
            checked_pause: false,
            turn_gap: None,
            change_history: Default::default(),
            received: 0,
            processed: 0,
            pending: Vec::with_capacity(frame_samples),
            history: VecDeque::new(),
            closed: false,
        })
    }

    pub fn options(&self) -> &EndpointOptions {
        &self.options
    }

    pub fn context_samples(&self) -> usize {
        self.context_samples
    }

    pub fn buffered_seconds(&self) -> f64 {
        (self.history.len() + self.pending.len()) as f64 / RATE
    }

    pub fn endpoint_calls(&self) -> usize {
        self.endpoint_calls
    }

    pub fn last_endpoint_probability(&self) -> Option<f64> {
        self.last_endpoint_probability
    }

    fn finish(&mut self, start: f64, end: f64, boundary: &str) -> Window {
        let window = Window {
            segment_id: self.segment_id,
            start,
            end,
            final_: true,
            boundary: boundary.into(),
        };
        self.segment_id += 1;
        self.confirmed_end = end;
        self.start = None;
        self.checked_pause = false;
        window
    }

    fn frame(&mut self, pcm: &[f32]) -> Result<Option<Window>> {
        let begin = self.processed as f64 / RATE;
        self.history.extend(pcm);
        let excess = self.history.len().saturating_sub(self.context_samples);
        self.history.drain(..excess);
        self.processed += pcm.len();
        let end = self.processed as f64 / RATE;
        let voiced = probability(self.speech.probability(pcm)?)? >= self.options.speech_threshold;
        // Recurrent VAD can stay active across a clean gap in a fast exchange.
        let mut background_only = false;
        if let Some(detector) = &mut self.turn_gap {
            self.change_history.push(pcm);
            // The VAD frame can straddle both sides of a short gap. Measure
            // it on smaller intervals and retain the midpoint even if speech
            // resumes before this VAD frame finishes.
            let step = if pcm.len().is_multiple_of(128) {
                128
            } else {
                pcm.len()
            };
            let mut gap_midpoint = None;
            background_only = true;
            for (i, part) in pcm.chunks(step).enumerate() {
                background_only &= detector.observe(part);
                if let Some(samples) = detector.gap() {
                    gap_midpoint =
                        Some(begin + ((i + 1) * step) as f64 / RATE - samples as f64 / (2. * RATE));
                }
            }
            if let (Some(start), Some(stop)) = (self.start, gap_midpoint)
                && self.last_voice - start >= 0.65
                && stop > start
            {
                return Ok(Some(self.finish(start, stop, "speaker_pause")));
            }
        }
        if voiced && !background_only {
            if self.start.is_none() {
                let start = self
                    .confirmed_end
                    .max(begin - self.options.pre_roll_seconds);
                self.start = Some(start);
                self.last_update = start;
            }
            self.last_voice = end;
            self.checked_pause = false;
        }
        let Some(start) = self.start else {
            return Ok(None);
        };
        if end - start >= self.options.max_segment_seconds - EPSILON {
            return Ok(Some(self.finish(start, end, "max_duration")));
        }
        if self.turn_gap.is_some()
            && self.processed.is_multiple_of(crate::CHANGE_HOP)
            && self.history.len() >= crate::LONG_TURN
        {
            let length = self
                .processed
                .saturating_sub(round_half_even_i64(start * RATE) as usize);
            if length >= crate::LONG_TURN && end - self.last_voice < 0.1 {
                let n = if length < crate::LONG_TURN + crate::CHANGE_HOP {
                    crate::LONG_TURN
                } else {
                    crate::CHANGE_WINDOW
                };
                let offset = self.history.len() - n;
                if let Some(mid) = self.change_history.scan_cached(n, || {
                    crate::first_change(&self.history.make_contiguous()[offset..])
                }) {
                    let stop = end - (n - mid) as f64 / RATE;
                    let window = self.finish(start, stop, "speaker_change");
                    self.start = Some(stop);
                    self.last_update = stop;
                    return Ok(Some(window));
                }
            }
        }
        let quiet = end - self.last_voice;
        let stop = end.min(self.last_voice + self.options.post_roll_seconds);
        if quiet >= self.options.silence_seconds - EPSILON && !self.checked_pause {
            if self.turn_gap.is_some() && quiet >= self.options.max_wait_seconds - EPSILON {
                return Ok(Some(self.finish(start, stop, "silence_timeout")));
            }
            let oldest = self.processed - self.history.len();
            let context_start = round_half_even_i64(start * RATE) as usize;
            let skip = context_start.saturating_sub(oldest);
            let context: Vec<f32> = self.history.range(skip..).copied().collect();
            let endpoint = probability(self.endpoint.probability(&context)?)?;
            self.last_endpoint_probability = Some(endpoint);
            self.endpoint_calls += 1;
            self.checked_pause = true;
            if endpoint >= self.options.endpoint_threshold {
                return Ok(Some(self.finish(start, stop, "semantic_endpoint")));
            }
        }
        if quiet >= self.options.max_wait_seconds - EPSILON {
            return Ok(Some(self.finish(start, stop, "silence_timeout")));
        }
        Ok(None)
    }
}

impl WindowSegmenter for ModelSegmenter {
    fn prefer_pauses(&mut self) {
        self.options.silence_seconds = self
            .options
            .silence_seconds
            .min(0.384_f64.max(self.options.post_roll_seconds));
        self.options.max_wait_seconds = self.options.silence_seconds;
        self.turn_gap = Some(Default::default());
    }

    fn start(&self) -> Option<f64> {
        self.start
    }

    fn feed(&mut self, samples: &[f32], offset: f64) -> Result<Vec<Window>> {
        if self.closed {
            return Err(AsrError::new("stream_closed", "分段器已经结束。"));
        }
        if !offset.is_finite() || (offset * RATE - self.received as f64).abs() > 0.5 {
            return Err(AsrError::new(
                "invalid_audio_window",
                "模型分段器需要从零开始的连续音频。",
            ));
        }
        let mut samples = validated_pcm(samples, true)?;
        self.received += samples.len();
        let mut finals = Vec::new();
        while !samples.is_empty() {
            let count = (self.frame_samples - self.pending.len()).min(samples.len());
            let (part, rest) = samples.split_at(count);
            self.pending.extend_from_slice(part);
            samples = rest;
            if self.pending.len() == self.frame_samples {
                let mut frame = std::mem::take(&mut self.pending);
                let window = self.frame(&frame);
                frame.clear();
                self.pending = frame;
                finals.extend(window?);
            }
        }
        Ok(finals)
    }

    fn partial(&mut self, end: f64) -> Option<Window> {
        let start = self.start?;
        if end - self.last_update < self.options.update_seconds - EPSILON {
            return None;
        }
        self.last_update = end;
        Some(Window::new(self.segment_id, start, end, false))
    }

    fn flush(&mut self, end: f64) -> Option<Window> {
        self.try_flush(end).ok().flatten()
    }

    fn try_flush(&mut self, end: f64) -> Result<Option<Window>> {
        if self.start.is_none() && self.pending.len() >= 1600 && !self.closed {
            self.pending.resize(self.frame_samples, 0.);
            let response = self.speech.probability(&self.pending).and_then(probability);
            if response.is_err() {
                self.close()?;
            }
            if response? >= self.options.speech_threshold {
                self.start = Some(
                    self.confirmed_end
                        .max(self.processed as f64 / RATE - self.options.pre_roll_seconds),
                );
            }
        }
        let window = self
            .start
            .filter(|&start| end > start)
            .map(|start| self.finish(start, end, "end"));
        self.close()?;
        Ok(window)
    }

    fn lookback_seconds(&self) -> f64 {
        self.options.pre_roll_seconds + self.frame_samples as f64 / RATE
    }

    fn close(&mut self) -> Result<()> {
        if !self.closed {
            self.closed = true;
            self.start = None;
            self.history = VecDeque::new();
            self.pending = Vec::new();
            self.speech.reset();
        }
        Ok(())
    }
}

impl Drop for ModelSegmenter {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn probability(value: f64) -> Result<f64> {
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(AsrError::new(
            "invalid_model_output",
            "检测模型必须返回 [0, 1] 内的概率。",
        ))
    }
}
