//! Caption history and width-based wrapping, independent of the UI.

use std::collections::{HashMap, HashSet};

use lc_asr_core::{Segment, StreamEvent};
use lc_asr_text::{SubtitleSplitter, join_fragments};
use lc_meetings::TranscriptEntry;
use lc_pycompat::strip;

use crate::{CaptionEntry, CaptionUpdate, Result, ServiceError, SubtitleSplit};

pub struct CaptionHistory {
    confirmed: Vec<CaptionEntry>,
    pub(crate) languages: HashMap<String, String>,
    pub(crate) corrections: Vec<lc_meetings::store::TextCorrection>,
    session: u64,
    segments: HashMap<u64, Segment>,
    retired: HashSet<u64>,
    sentences: HashMap<u64, (usize, Vec<u64>)>,
    revised_pending: HashSet<u64>,
}

impl Default for CaptionHistory {
    fn default() -> Self {
        Self {
            confirmed: Vec::new(),
            languages: HashMap::new(),
            corrections: Vec::new(),
            session: 1,
            segments: HashMap::new(),
            retired: HashSet::new(),
            sentences: HashMap::new(),
            revised_pending: HashSet::new(),
        }
    }
}

fn source_language<'a>(segments: impl Iterator<Item = &'a Segment>) -> String {
    let mut languages = segments
        .filter(|s| !strip(&s.text).is_empty())
        .map(|s| s.language.as_str())
        .filter(|s| !matches!(*s, "" | "unknown" | "auto"));
    let first = languages.next().unwrap_or("");
    if languages.any(|s| s != first) {
        "auto".into()
    } else {
        first.into()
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
        self.revised_pending.clear();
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
        self.languages.clear();
        let before = self.confirmed.len();
        for event in batch {
            self.apply_validated(event);
        }
        let pending = self.pending();
        if let Some(p) = &pending {
            self.languages
                .insert(p.key.clone(), source_language(self.segments.values()));
        }
        Ok(CaptionUpdate {
            confirmed: self.confirmed[before..].to_vec(),
            pending,
        })
    }

    fn apply_validated(&mut self, event: &StreamEvent) {
        if let Some(sentence) = &event.sentence {
            if self.sentences.contains_key(&sentence.id) {
                return;
            }
            // A committed file row can be edited while its semantic sentence
            // is still open. Don't let the grouper's old copy resurrect it.
            let revised = sentence
                .segment_ids
                .iter()
                .any(|id| self.revised_pending.contains(id))
                .then(|| {
                    join_fragments(
                        sentence
                            .segment_ids
                            .iter()
                            .filter_map(|id| self.segments.get(id).map(|s| s.text.as_str())),
                    )
                });
            self.languages.insert(
                format!("{}:{}", self.session, sentence.id),
                source_language(
                    sentence
                        .segment_ids
                        .iter()
                        .filter_map(|k| self.segments.get(k)),
                ),
            );
            for &id in &sentence.segment_ids {
                self.retired.insert(id);
                self.segments.remove(&id);
                self.revised_pending.remove(&id);
            }
            let text = strip(revised.as_deref().unwrap_or(&sentence.text));
            if text.is_empty() {
                self.sentences.insert(sentence.id, (usize::MAX, Vec::new()));
                return;
            }
            self.sentences.insert(
                sentence.id,
                (self.confirmed.len(), sentence.segment_ids.clone()),
            );
            self.confirmed.push(CaptionEntry {
                key: format!("{}:{}", self.session, sentence.id),
                text: text.into(),
                start_seconds: sentence.start_seconds,
                pending: false,
            });
        } else if let Some(segment) = &event.segment
            && !self.retired.contains(&segment.id)
            && self
                .segments
                .get(&segment.id)
                .is_none_or(|old| segment.revision >= old.revision)
        {
            // Silent final windows have no semantic sentence to retire them.
            if segment.final_ && strip(&segment.text).is_empty() {
                self.segments.remove(&segment.id);
                self.retired.insert(segment.id);
            } else {
                self.segments.insert(segment.id, segment.clone());
            }
        }
    }

    /// A live transcript row represents one sentence. In file mode many
    /// individually durable rows can form a sentence. Locate them by source
    /// id, never by text or rounded time, including after silent windows.
    pub(crate) fn revise(
        &mut self,
        entry: &TranscriptEntry,
        all: &[TranscriptEntry],
    ) -> Option<CaptionEntry> {
        let (kind, source) = entry.source_key.split_once(':')?;
        let id = source.parse::<u64>().ok()?;
        let (index, text) = match kind {
            "live" => (self.sentences.get(&id)?.0, entry.text.clone()),
            "file" => {
                if let Some(segment) = self.segments.get_mut(&id) {
                    segment.text.clone_from(&entry.text);
                    self.revised_pending.insert(id);
                    return self.pending();
                }
                let (index, ids) = self.sentences.values().find(|(_, ids)| ids.contains(&id))?;
                let parts = ids
                    .iter()
                    .map(|id| {
                        let key = format!("file:{id}");
                        all.iter()
                            .find(|e| e.source_key == key)
                            .map(|e| e.text.as_str())
                    })
                    .collect::<Option<Vec<_>>>()?;
                (*index, join_fragments(parts))
            }
            _ => return None,
        };
        let caption = self.confirmed.get_mut(index)?;
        caption.text = text;
        Some(caption.clone())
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
        let text = join_fragments(segments.iter().map(|segment| segment.text.as_str()));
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
