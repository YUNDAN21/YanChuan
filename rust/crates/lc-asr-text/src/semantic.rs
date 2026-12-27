use lc_asr_core::{Segment, Sentence, SentenceGrouper};
use lc_pycompat::{is_word_char, strip};

use crate::matches_ignorecase;

const ENDINGS: &str = "。！？.!?";
const CLOSERS: &str = "\"'”’」』）)";
const CONTINUATIONS: &[&str] = &[
    "and", "but", "because", "if", "although", "however", "dr", "mr", "mrs", "e.g",
];

/// Preserve the grouper's original inter-segment spacing when a spelling is
/// revised. Boundaries come from recognition and are never inferred again.
pub fn join_fragments<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut text = String::new();
    for part in parts {
        let value = strip(part);
        if value.is_empty() {
            continue;
        }
        if text.as_bytes().last().is_some_and(u8::is_ascii)
            && value.as_bytes().first().is_some_and(u8::is_ascii)
        {
            text.push(' ');
        }
        text.push_str(value);
    }
    text
}

pub struct SemanticGrouper {
    max_seconds: f64,
    pending: Vec<Segment>,
    next_id: u64,
}

impl Default for SemanticGrouper {
    fn default() -> Self {
        Self::new(60.0)
    }
}

impl SemanticGrouper {
    pub fn new(max_seconds: f64) -> Self {
        Self {
            max_seconds,
            pending: Vec::new(),
            next_id: 0,
        }
    }

    pub fn complete(text: &str) -> bool {
        let text = strip(text);
        if !text
            .trim_end_matches(|c| CLOSERS.contains(c))
            .ends_with(|c| ENDINGS.contains(c))
        {
            return false;
        }
        let core = strip(text.trim_end_matches(|c| ENDINGS.contains(c) || CLOSERS.contains(c)));
        let word: Vec<char> = core.strip_suffix('.').unwrap_or(core).chars().collect();
        if CONTINUATIONS.iter().any(|pattern| {
            let Some(start) = word.len().checked_sub(pattern.len()) else {
                return false;
            };
            (start == 0 || !is_word_char(word[start - 1]))
                && matches_ignorecase(&word[start..], pattern)
        }) {
            return false;
        }
        if [
            "因为",
            "但是",
            "如果",
            "以及",
            "然后",
            "所以",
            "そして",
            "けれど",
            "ので",
        ]
        .iter()
        .any(|ending| core.ends_with(ending))
        {
            return false;
        }
        [('（', '）'), ('(', ')'), ('「', '」'), ('“', '”')]
            .into_iter()
            .all(|(left, right)| text.matches(left).count() <= text.matches(right).count())
    }

    fn finish(&mut self, reason: &str) -> Sentence {
        let text = join_fragments(self.pending.iter().map(|segment| segment.text.as_str()));
        let sentence = Sentence {
            id: self.next_id,
            start_seconds: self.pending[0].start_seconds,
            end_seconds: self.pending.last().unwrap().end_seconds,
            text,
            segment_ids: self.pending.drain(..).map(|segment| segment.id).collect(),
            boundary: reason.into(),
        };
        self.next_id += 1;
        sentence
    }
}

impl SentenceGrouper for SemanticGrouper {
    fn add(&mut self, segment: Segment) -> Vec<Sentence> {
        if strip(&segment.text).is_empty() {
            return Vec::new();
        }
        let mut emitted = Vec::new();
        if self
            .pending
            .last()
            .is_some_and(|last| segment.start_seconds - last.end_seconds >= 1.5)
        {
            emitted.push(self.finish("long_pause"));
        }
        self.pending.push(segment);
        let segment = self.pending.last().unwrap();
        let span = segment.end_seconds - self.pending[0].start_seconds;
        if span >= self.max_seconds {
            emitted.push(self.finish("max_duration"));
        } else if segment.boundary == "semantic_endpoint" {
            emitted.push(self.finish("semantic_endpoint"));
        } else if segment.boundary != "max_duration" && Self::complete(&segment.text) {
            emitted.push(self.finish("sentence_and_pause"));
        }
        emitted
    }

    fn flush(&mut self) -> Vec<Sentence> {
        if self.pending.is_empty() {
            Vec::new()
        } else {
            vec![self.finish("end")]
        }
    }
}
