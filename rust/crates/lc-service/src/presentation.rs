//! Caption history and width-based wrapping, independent of the UI.

use std::collections::{HashMap, HashSet};

use lc_asr_core::{Segment, StreamEvent};
use lc_asr_text::SubtitleSplitter;
use lc_pycompat::strip;

use crate::{CaptionEntry, CaptionUpdate, Result, ServiceError, SubtitleSplit};

pub struct CaptionHistory {
    confirmed: Vec<CaptionEntry>,
    session: u64,
    segments: HashMap<u64, Segment>,
    retired: HashSet<u64>,
    sentences: HashSet<u64>,
}

impl Default for CaptionHistory {
    fn default() -> Self {
        Self {
            confirmed: Vec::new(),
            session: 1,
            segments: HashMap::new(),
            retired: HashSet::new(),
            sentences: HashSet::new(),
        }
    }
}

impl CaptionHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_session(&mut self) {
        self.session += 1;
        self.segments.clear();
        self.retired.clear();
        self.sentences.clear();
    }

    pub fn confirmed(&self) -> &[CaptionEntry] {
        &self.confirmed
    }

    pub fn apply(&mut self, event: &StreamEvent) -> Result<()> {
        validate_time(event)?;
        self.apply_validated(event);
        Ok(())
    }

    pub fn project(&mut self, batch: &[StreamEvent]) -> Result<CaptionUpdate> {
        for event in batch {
            validate_time(event)?;
        }
        let before = self.confirmed.len();
        for event in batch {
            self.apply_validated(event);
        }
        Ok(CaptionUpdate {
            confirmed: self.confirmed[before..].to_vec(),
            pending: self.pending(),
        })
    }

    fn apply_validated(&mut self, event: &StreamEvent) {
        if let Some(sentence) = &event.sentence {
            if !self.sentences.insert(sentence.id) {
                return;
            }
            for &id in &sentence.segment_ids {
                self.retired.insert(id);
                self.segments.remove(&id);
            }
            let text = strip(&sentence.text);
            if !text.is_empty() {
                self.confirmed.push(CaptionEntry {
                    key: format!("{}:{}", self.session, sentence.id),
                    text: text.into(),
                    start_seconds: sentence.start_seconds,
                    pending: false,
                });
            }
        } else if let Some(segment) = &event.segment
            && !self.retired.contains(&segment.id)
            && self
                .segments
                .get(&segment.id)
                .is_none_or(|old| segment.revision >= old.revision)
        {
            self.segments.insert(segment.id, segment.clone());
        }
    }

    pub fn pending(&self) -> Option<CaptionEntry> {
        let mut segments: Vec<_> = self.segments.values().collect();
        segments.sort_by(|a, b| {
            a.start_seconds
                .partial_cmp(&b.start_seconds)
                .expect("caption times are finite")
                .then_with(|| a.id.cmp(&b.id))
        });
        let first = segments.first()?;
        let mut text = String::new();
        for segment in &segments {
            let part = strip(&segment.text);
            if part.is_empty() {
                continue;
            }
            if text.as_bytes().last().is_some_and(u8::is_ascii) && part.as_bytes()[0].is_ascii() {
                text.push(' ');
            }
            text.push_str(part);
        }
        if text.is_empty() {
            return None;
        }
        Some(CaptionEntry {
            key: format!("pending:{}:{}", self.session, first.id),
            text,
            start_seconds: first.start_seconds,
            pending: true,
        })
    }
}

fn validate_time(event: &StreamEvent) -> Result<()> {
    let start = event
        .sentence
        .as_ref()
        .map(|sentence| sentence.start_seconds)
        .or_else(|| event.segment.as_ref().map(|segment| segment.start_seconds));
    if start.is_some_and(|seconds| !seconds.is_finite()) {
        return Err(ServiceError::request_failed("转写时间范围无效"));
    }
    Ok(())
}

pub fn semantic_lines(
    text: &str,
    width: f64,
    measure: &dyn Fn(&str) -> f64,
) -> Result<Vec<String>> {
    if width <= 0.0 && width.is_finite() {
        let text = strip(text);
        return Ok(if text.is_empty() {
            vec![]
        } else {
            vec![text.into()]
        });
    }
    Ok(SubtitleSplitter::default()
        .split(text, Some(width), Some(measure))?
        .into_iter()
        .filter_map(|cue| {
            let text = strip(&cue.text);
            (!text.is_empty()).then(|| text.to_owned())
        })
        .collect())
}

pub fn split_subtitle(request: &SubtitleSplit) -> Result<Vec<String>> {
    if request.width > 0.0
        && request
            .glyph_widths
            .values()
            .any(|width| !width.is_finite())
    {
        return Err(ServiceError::new(
            "invalid_options",
            "字幕可用宽度必须为有限正数。",
        ));
    }
    semantic_lines(&request.text, request.width, &|text| {
        text.chars()
            .map(|glyph| request.glyph_widths.get(&glyph).copied().unwrap_or(12.0))
            .sum()
    })
}

pub fn compact_lines(
    history: &CaptionHistory,
    width: f64,
    measure: &dyn Fn(&str) -> f64,
) -> Result<[String; 2]> {
    let mut rows = [String::new(), String::new()];
    let confirmed = &history.confirmed;
    let pending = history.pending();
    for entry in confirmed[confirmed.len().saturating_sub(2)..]
        .iter()
        .chain(pending.iter())
    {
        for line in semantic_lines(&entry.text, width, measure)? {
            rows.rotate_left(1);
            rows[1] = line;
        }
    }
    Ok(rows)
}
