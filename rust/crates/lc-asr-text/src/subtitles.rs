use lc_asr_core::asr_serde::{Deserialize, Serialize};
use lc_asr_core::{AsrError, Result, Serializable};
use lc_pycompat::{is_space, is_word_char, strip};

use crate::matches_ignorecase;
use crate::unicode::{is_combining, is_digit};

const ENGLISH_CONNECTORS: &[&str] = &[
    "and",
    "but",
    "because",
    "although",
    "however",
    "therefore",
    "while",
    "when",
    "which",
    "so that",
];
const CJK_CONNECTORS: &[&str] = &[
    "但是",
    "不过",
    "因为",
    "所以",
    "然后",
    "而且",
    "并且",
    "同时",
    "接下来",
    "如果",
    "虽然",
    "しかし",
    "けれど",
    "それから",
    "そして",
    "そのため",
];
const ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "vs", "etc", "e.g", "i.e",
];
const CLOSERS: &str = "”’」』）》】)]}";
const OPENERS: &str = "“‘「『（《【([{";
const ENDING: &str = "。！？!?；;\n";
const CLAUSE: &str = "，、,:：";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "lc_asr_core::asr_serde")]
pub struct SubtitleCue {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub boundary: String,
}

impl Serializable for SubtitleCue {}

pub struct SubtitleSplitter {
    max_units: usize,
}

impl Default for SubtitleSplitter {
    fn default() -> Self {
        Self { max_units: 48 }
    }
}

impl SubtitleSplitter {
    pub fn new(max_units: usize) -> Result<Self> {
        if max_units < 4 {
            return Err(AsrError::new(
                "invalid_options",
                "字幕长度预算必须为不小于 4 的整数。",
            ));
        }
        Ok(Self { max_units })
    }

    pub fn split(
        &self,
        text: &str,
        max_width: Option<f64>,
        measure: Option<&dyn Fn(&str) -> f64>,
    ) -> Result<Vec<SubtitleCue>> {
        if max_width.is_some() != measure.is_some() {
            return Err(AsrError::new(
                "invalid_options",
                "字幕宽度与测量函数须同时提供。",
            ));
        }
        if max_width.is_some_and(|width| !width.is_finite() || width <= 0.0) {
            return Err(AsrError::new(
                "invalid_options",
                "字幕可用宽度必须为有限正数。",
            ));
        }
        if strip(text).is_empty() {
            return Ok(Vec::new());
        }
        let (mut offsets, chars): (Vec<usize>, Vec<char>) = text.char_indices().unzip();
        offsets.push(text.len());
        let connectors = connector_starts(&chars);
        let cuts = punctuation_cuts(&chars);
        let mut result = Vec::new();
        let mut start = 0;

        while start < chars.len() {
            let slice = |end: usize| &text[offsets[start]..offsets[end]];
            let mut limit = start;
            for end in start + 1..=chars.len() {
                let value = strip(slice(end));
                let fits = units(value.chars()) <= self.max_units
                    && max_width
                        .zip(measure)
                        .is_none_or(|(width, measure)| measure(value) <= width);
                if !fits {
                    break;
                }
                limit = end;
            }
            if limit == start {
                return Err(AsrError::new(
                    "subtitle_width_too_small",
                    "字幕可用宽度不足以容纳一个字符。",
                ));
            }
            let candidates = start + 1..=limit;
            let (end, boundary) = if let Some(end) = candidates
                .clone()
                .find(|&end| cuts[end] == Some("sentence"))
            {
                (end, "sentence")
            } else if limit == chars.len() {
                (limit, cuts[limit].unwrap_or("end"))
            } else if let Some(end) = candidates.clone().rfind(|&end| cuts[end] == Some("clause")) {
                (end, "clause")
            } else if let Some(end) = candidates.clone().rfind(|&end| {
                connectors[end] && units(chars[start..end].iter().copied()) >= self.max_units / 4
            }) {
                (end, "phrase")
            } else if let Some(end) = candidates
                .clone()
                .rfind(|&end| is_space(chars[end - 1]) && safe_cut(&chars, end))
            {
                (end, "word")
            } else {
                let end = candidates
                    .rev()
                    .find(|&end| safe_cut(&chars, end))
                    .unwrap_or(limit);
                (end, "width")
            };
            result.push(SubtitleCue {
                start,
                end,
                text: slice(end).into(),
                boundary: boundary.into(),
            });
            start = end;
        }
        Ok(result)
    }
}

fn units(chars: impl Iterator<Item = char>) -> usize {
    chars
        .map(|character| {
            if is_combining(character) {
                0
            } else if character.is_ascii() {
                1
            } else {
                2
            }
        })
        .sum()
}

fn safe_cut(text: &[char], index: usize) -> bool {
    if index == text.len() {
        return true;
    }
    let (before, after) = (text[index - 1], text[index]);
    !(CLOSERS.contains(after)
        || ENDING.contains(after)
        || CLAUSE.contains(after)
        || after == '.'
        || OPENERS.contains(before)
        || is_combining(after)
        || matches!(
            after,
            '\u{fe0e}' | '\u{fe0f}' | '\u{200d}' | '\u{1f3fb}'..='\u{1f3ff}'
        )
        || before == '\u{200d}'
        || (before.is_ascii_alphanumeric() && after.is_ascii_alphanumeric()))
}

fn connector_starts(text: &[char]) -> Vec<bool> {
    let mut starts = vec![false; text.len()];
    let mut start = 0;
    while start < text.len() {
        let english = if start == 0 || !is_word_char(text[start - 1]) {
            ENGLISH_CONNECTORS.iter().find_map(|pattern| {
                let end = start + pattern.len();
                text.get(start..end)
                    .filter(|span| matches_ignorecase(span, pattern))
                    .filter(|_| !text.get(end).copied().is_some_and(is_word_char))
                    .map(|_| end)
            })
        } else {
            None
        };
        let end = english.or_else(|| {
            CJK_CONNECTORS.iter().find_map(|pattern| {
                let end = start + pattern.chars().count();
                text.get(start..end)
                    .filter(|span| span.iter().copied().eq(pattern.chars()))
                    .map(|_| end)
            })
        });
        if let Some(end) = end {
            starts[start] = start > 0;
            start = end;
        } else {
            start += 1;
        }
    }
    starts
}

fn punctuation_cuts(text: &[char]) -> Vec<Option<&'static str>> {
    let mut cuts = vec![None; text.len() + 1];
    for (index, &character) in text.iter().enumerate() {
        let end = index + 1;
        let terminal = if character == '.' {
            let decimal = index > 0
                && is_digit(text[index - 1])
                && text.get(end).copied().is_some_and(is_digit);
            let abbreviation = ABBREVIATIONS.iter().any(|pattern| {
                let offsets = pattern.match_indices('.').map(|(i, _)| i)
                    .chain(std::iter::once(pattern.len()));
                offsets.into_iter().any(|offset| {
                    let Some(start) = index.checked_sub(offset) else {
                        return false;
                    };
                    let stop = start + pattern.len();
                    text.get(stop) == Some(&'.')
                        && (start == 0 || !is_word_char(text[start - 1]))
                        && matches_ignorecase(&text[start..stop], pattern)
                })
            });
            !decimal && !abbreviation
        } else {
            ENDING.contains(character)
        };
        let reason = if terminal {
            "sentence"
        } else if CLAUSE.contains(character) {
            "clause"
        } else {
            continue;
        };
        let mut cut = end;
        while text.get(cut).is_some_and(|&c| CLOSERS.contains(c)) {
            cut += 1;
        }
        while matches!(text.get(cut), Some(' ' | '\t')) {
            cut += 1;
        }
        cuts[cut] = Some(reason);
    }
    cuts
}
