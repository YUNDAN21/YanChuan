//! Local-only recognition hints and explicit, single-pass spelling corrections.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use lc_asr_core::{Segment, Sentence};
mod active;
mod book;
pub(crate) use active::ActiveLexicon;
pub use book::{LexiconBook, LexiconGroup};
use serde::{Deserialize, Serialize};

use crate::{Result, ServiceError};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lexicon {
    pub enabled: bool,
    pub hints: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guarded: bool,
    pub entries: Vec<Term>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Term {
    pub standard: String,
    #[serde(default)]
    pub alias: String,
}

#[derive(Default)]
pub(crate) struct Vocabulary {
    pub context: String,
    pub review_only: bool,
    pub when: Option<Arc<lc_asr_pipeline::ContextFilter>>,
    pub filter: Option<Arc<lc_asr_pipeline::ContextFilter>>,
    replacements: HashMap<char, Vec<(String, String)>>,
}

fn invalid(reason: impl Into<String>) -> ServiceError {
    ServiceError::new("invalid_lexicon", reason)
}

fn valid_word(word: &str) -> bool {
    !word.is_empty()
        && word == word.trim()
        && word.chars().count() <= 64
        && word.chars().any(char::is_alphanumeric)
        && !word
            .chars()
            .any(|c| c.is_control() || "<>|,，→\u{2028}\u{2029}".contains(c))
}

impl Lexicon {
    pub(crate) fn active(data: &Path) -> Result<Vocabulary> {
        LexiconBook::active(data)
    }

    pub fn load(data: &Path) -> Result<Self> {
        Ok(LexiconBook::load(data)?.universal)
    }

    pub fn save(&self, data: &Path) -> Result<()> {
        let mut book = LexiconBook::load(data)?;
        book.universal = self.clone();
        book.persist(data).map(|_| ())
    }

    pub(crate) fn compile(&self) -> Result<Vocabulary> {
        if self.entries.len() > 1000 {
            return Err(invalid("词库最多可保存 1000 条。"));
        }
        let mut seen = HashSet::new();
        let mut standards = Vec::new();
        let mut rules = HashMap::new();
        let mut singles = HashSet::new();
        for (i, term) in self.entries.iter().enumerate() {
            let (standard, alias) = (term.standard.as_str(), term.alias.as_str());
            let row = i + 1;
            if !valid_word(standard)
                || (!alias.is_empty()
                    && (!valid_word(alias)
                        || alias.chars().filter(|c| c.is_alphanumeric()).count() < 2))
            {
                return Err(invalid(format!(
                    "第 {row} 行无效。每项限 64 字，易错写法至少含两个文字或数字，不能含逗号、箭头、尖括号或竖线。"
                )));
            }
            if seen.insert(standard) {
                standards.push(standard);
            }
            if alias.is_empty() {
                if !singles.insert(standard) {
                    return Err(invalid(format!("第 {row} 行标准词重复。")));
                }
            } else if let Some((prior, line)) = rules.insert(alias, (standard, row)) {
                let reason = if prior == standard {
                    "重复"
                } else {
                    "冲突"
                };
                return Err(invalid(format!(
                    "第 {row} 行与第 {line} 行的易错写法{reason}。"
                )));
            }
        }
        let mut compiled = Vocabulary::default();
        if self.hints && !standards.is_empty() {
            let words = standards.join(", ");
            if standards.len() > 64 || words.len() > 512 {
                return Err(invalid(
                    "提示最多含 64 个不同标准词，含分隔符共 512 个 UTF-8 字节。请精简词表或关闭识别提示。",
                ));
            }
            // Same system turn as core_qwen3_prompt::build(..., hotwords).
            compiled.context = format!("The following words may appear in the audio: {words}.");
            if self.guarded {
                let exact = standards
                    .iter()
                    .map(|word| word.to_string())
                    .collect::<Vec<_>>();
                compiled.filter = Some(Arc::new(move |text| {
                    exact.iter().any(|word| contains_term(text, word))
                }));
            }
        }
        if !rules.is_empty() {
            for (alias, (standard, row)) in rules {
                if seen.contains(alias) {
                    return Err(invalid(format!("第 {row} 行易错写法与标准词冲突。")));
                }
                compiled.insert(alias, standard);
            }
            // Consume existing standards as a whole to protect nested spellings.
            for word in standards {
                compiled.insert(word, word);
            }
            for bucket in compiled.replacements.values_mut() {
                bucket.sort_by_key(|(word, _)| std::cmp::Reverse(word.len()));
            }
        }
        Ok(if self.enabled {
            compiled
        } else {
            Vocabulary::default()
        })
    }
}

impl Vocabulary {
    pub fn fallback_context(&self) -> &str {
        if self.when.is_some() {
            ""
        } else {
            &self.context
        }
    }

    fn insert(&mut self, from: &str, to: &str) {
        self.replacements
            .entry(from.chars().next().unwrap())
            .or_default()
            .push((from.into(), to.into()));
    }

    pub fn correct_partial(&self, segment: &mut Segment) {
        if !self.review_only
            && let Some(text) = self.correct(&segment.text)
        {
            segment.text = text;
        }
    }

    fn correct(&self, text: &str) -> Option<String> {
        if self.replacements.is_empty() || self.when.as_ref().is_some_and(|matches| !matches(text))
        {
            return None;
        }
        let mut result = String::new();
        let mut cursor = 0;
        let mut copied = 0;
        while cursor < text.len() {
            let rest = &text[cursor..];
            let first = rest.chars().next().unwrap();
            let matched = self.replacements.get(&first).and_then(|rules| {
                rules.iter().find(|(from, to)| {
                    rest.starts_with(from)
                        && (from == to || bounded(&text[..cursor], from, &rest[from.len()..]))
                })
            });
            if let Some((from, to)) = matched {
                if from != to {
                    result.push_str(&text[copied..cursor]);
                    result.push_str(to);
                    copied = cursor + from.len();
                }
                cursor += from.len();
            } else {
                cursor += first.len_utf8();
            }
        }
        if copied == 0 {
            return None;
        }
        result.push_str(&text[copied..]);
        Some(result)
    }
}

/// A prompted spelling in an unrelated substring is not a vocabulary hit.
/// CJK terms can occur directly inside running text.
fn contains_term(text: &str, word: &str) -> bool {
    let token = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        !(token(word.chars().next().unwrap()) && text[..i].chars().next_back().is_some_and(token)
            || token(word.chars().next_back().unwrap())
                && text[i + word.len()..].chars().next().is_some_and(token))
    })
}

fn bounded(before: &str, word: &str, after: &str) -> bool {
    let short = word.chars().filter(|c| c.is_alphanumeric()).count() <= 2;
    let touches = |edge: char, neighbor: char| {
        let ascii = |c: char| c.is_ascii_alphanumeric() || c == '_';
        (ascii(edge) && ascii(neighbor)) || (short && !ascii(edge) && neighbor.is_alphanumeric())
    };
    !before
        .chars()
        .next_back()
        .is_some_and(|c| touches(word.chars().next().unwrap(), c))
        && !after
            .chars()
            .next()
            .is_some_and(|c| touches(word.chars().next_back().unwrap(), c))
}

/// Correct each window once, then keep the grouper's original boundaries.
/// Never invent a match across a committed file checkpoint.
#[derive(Default)]
pub(crate) struct Projection {
    pending: HashMap<u64, Part>,
}

struct Part {
    suggestion: Option<String>,
    corrected: String,
    raw: Option<String>,
    first: Option<String>,
}

impl Projection {
    pub fn segment(
        &mut self,
        vocab: &Vocabulary,
        segment: &mut Segment,
        first: Option<String>,
    ) -> Option<String> {
        // Unchanged parts must also survive a group switch before a sentence closes.
        // A cue scopes the vocabulary. It is not independent evidence that a
        // name is misspelled, even if the prompt and the alias agree.
        let mut suggestion = None;
        let raw = if vocab.review_only {
            let candidate = vocab
                .correct(&segment.text)
                .unwrap_or_else(|| segment.text.clone());
            let original = first
                .as_ref()
                .map(|plain| std::mem::replace(&mut segment.text, plain.clone()));
            if candidate != segment.text {
                suggestion = Some(candidate);
            }
            original
        } else {
            vocab
                .correct(&segment.text)
                .map(|text| std::mem::replace(&mut segment.text, text))
        };
        if segment.final_ && !segment.text.trim().is_empty() {
            self.pending.insert(
                segment.id,
                Part {
                    suggestion,
                    corrected: segment.text.clone(),
                    raw: raw.clone(),
                    first,
                },
            );
        }
        raw
    }

    pub fn suggestion(&self, ids: &[u64]) -> Option<String> {
        let parts = ids
            .iter()
            .map(|id| self.pending.get(id))
            .collect::<Option<Vec<_>>>()?;
        parts.iter().any(|p| p.suggestion.is_some()).then(|| {
            lc_asr_text::join_fragments(
                parts
                    .iter()
                    .map(|p| p.suggestion.as_deref().unwrap_or(&p.corrected)),
            )
        })
    }

    /// Do not attach a partial or a cross-checkpoint reconstruction to a new sentence.
    pub fn first_pass(&self, sentence: &Sentence) -> Option<String> {
        let parts = sentence
            .segment_ids
            .iter()
            .map(|id| self.pending.get(id))
            .collect::<Option<Vec<_>>>()?;
        if !parts.iter().any(|p| p.first.is_some()) {
            return None;
        }
        let join = lc_asr_text::join_fragments(
            parts
                .iter()
                .map(|p| p.raw.as_deref().unwrap_or(&p.corrected)),
        );
        if join != sentence.text {
            return None;
        }
        let raw = lc_asr_text::join_fragments(parts.iter().map(|p| {
            p.first
                .as_deref()
                .or(p.raw.as_deref())
                .unwrap_or(&p.corrected)
        }));
        (raw != sentence.text).then_some(raw)
    }

    pub fn sentence(&mut self, vocab: &Vocabulary, sentence: &mut Sentence) -> Option<String> {
        let parts = sentence
            .segment_ids
            .iter()
            .map(|id| self.pending.remove(id))
            .collect::<Option<Vec<_>>>();
        let corrected = match parts {
            Some(parts) if !parts.is_empty() => {
                if !parts
                    .iter()
                    .any(|p| p.raw.is_some() || p.suggestion.is_some())
                {
                    return None;
                }
                lc_asr_text::join_fragments(parts.iter().map(|p| p.corrected.as_str()))
            }
            // Do not match a cue in one segment to an alias in another when
            // some of the segments predate a file resume checkpoint.
            _ if vocab.when.is_some() => return None,
            _ => vocab.correct(&sentence.text)?,
        };
        (corrected != sentence.text).then(|| std::mem::replace(&mut sentence.text, corrected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Lexicon {
        Lexicon {
            enabled: true,
            hints: true,
            guarded: true,
            entries: [
                ("云图", "云途"),
                ("云图助手", "云途助手"),
                ("云图助手版", "云途专业版"),
                ("", "星图"),
                ("", "云图助手中心"),
                ("YanC", "YanChuan"),
                ("言传软件", "言川软件"),
                ("研传软件", "言川软件"),
            ]
            .into_iter()
            .map(|(alias, standard)| Term {
                standard: standard.into(),
                alias: alias.into(),
            })
            .collect(),
        }
    }

    #[test]
    fn bounded_longest_once_and_explicit_pairs_only() {
        let vocab = fixture().compile().unwrap();
        assert_eq!(
            vocab
                .correct("云图。云图助手版在测试，云图助手中心。YanC")
                .unwrap(),
            "云途。云途专业版在测试，云图助手中心。YanChuan"
        );
        for line in [
            "白云图案",
            "言传身教",
            "星途",
            "XYanC",
            "YanC2",
            "YanC_foo",
            "云途助手",
        ] {
            assert!(vocab.correct(line).is_none());
        }
        assert_eq!(
            vocab.correct("请用研传软件和言传软件。").unwrap(),
            "请用言川软件和言川软件。"
        );
    }

    #[test]
    fn guarded_hints_require_a_whole_standard_not_a_fragment_or_alias() {
        let mut lexicon = fixture();
        let guard = lexicon.compile().unwrap().filter.unwrap();
        for line in [
            "独立的星图工具",
            "测试 YanChuan 版本",
            "我们的言川软件",
            "新云途助手",
        ] {
            assert!(guard(line));
        }
        for line in [
            "我们在言川县",
            "YanChuan2",
            "_YanChuan",
            "XYanChuan",
            "云图",
            "研传软件",
            "",
        ] {
            assert!(!guard(line));
        }
        lexicon.guarded = false;
        assert!(lexicon.compile().unwrap().filter.is_none());
        lexicon.guarded = true;
        lexicon.hints = false;
        assert!(lexicon.compile().unwrap().filter.is_none());
    }

    #[test]
    fn no_cross_window_rewrite_or_change_to_semantic_ids() {
        let vocab = fixture().compile().unwrap();
        let mut projection = Projection::default();
        let mut sentence = Sentence {
            id: 9,
            start_seconds: 0.,
            end_seconds: 2.,
            text: "言传软件云图助手".into(),
            segment_ids: vec![0, 1],
            boundary: "end".into(),
        };
        for (id, text) in [(0, "言传"), (1, "软件云图助手")] {
            projection.segment(&vocab, &mut Segment::new(id, 0., 1., text), None);
        }
        assert_eq!(
            projection.sentence(&vocab, &mut sentence).unwrap(),
            "言传软件云图助手"
        );
        assert_eq!(sentence.text, "言传软件云途助手");
        assert_eq!(sentence.segment_ids, [0, 1]);
        assert!(projection.pending.is_empty());
    }

    #[test]
    fn hint_budget_only_unique_standards_no_silent_truncation() {
        let mut lexicon = fixture();
        let vocab = lexicon.compile().unwrap();
        assert!(vocab.context.contains("星图"));
        assert!(!vocab.context.contains("研传软件"));
        assert_eq!(vocab.context.matches("言川软件").count(), 1);
        lexicon.enabled = false;
        let off = lexicon.compile().unwrap();
        assert_eq!(off.context, "");
        assert!(off.correct("云图助手").is_none());
        lexicon.enabled = true;
        for i in 0..70 {
            lexicon.entries.push(Term {
                standard: format!("测试词{i}"),
                alias: String::new(),
            });
        }
        assert!(lexicon.compile().is_err());
        lexicon.hints = false;
        let rules = lexicon.compile().unwrap();
        assert!(rules.context.is_empty());
        assert!(rules.correct("云图助手").is_some());
    }
}
