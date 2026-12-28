//! A shared vocabulary plus one optional subject. Only explicit lexicon calls
//! may return this data. In particular no terms or group names enter events.
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use lc_pycompat::JsonOptions;
use serde::{Deserialize, Serialize};

use super::{Lexicon, Term, Vocabulary, invalid};
use crate::{Result, ServiceError, config};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LexiconGroup {
    pub name: String,
    pub entries: Vec<Term>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LexiconBook {
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<String>,
    pub universal: Lexicon,
    pub active_group: Option<String>,
    pub groups: Vec<LexiconGroup>,
}

impl LexiconBook {
    fn read(data: &Path) -> Result<Self> {
        let universal = match config::read_settings(&data.join("asr-lexicon.json"))? {
            Some(map) if map.contains_key("universal") => {
                return config::deserialize_settings(map.into());
            }
            Some(map) => config::deserialize_settings(map.into())?,
            None => Lexicon {
                hints: true,
                guarded: true,
                ..Lexicon::default()
            },
        };
        Ok(Self {
            universal,
            revision: 0,
            cues: Vec::new(),
            active_group: None,
            groups: Vec::new(),
        })
    }

    pub fn load(data: &Path) -> Result<Self> {
        let book = Self::read(data)?;
        book.compile()?;
        Ok(book)
    }

    pub(super) fn active(data: &Path) -> Result<Vocabulary> {
        Self::read(data)?.compile()
    }

    fn compile(&self) -> Result<Vocabulary> {
        if self.groups.len() > 32 {
            return Err(invalid("最多可建 32 个专题词库。"));
        }
        let total = self.universal.entries.len()
            + self.groups.iter().map(|g| g.entries.len()).sum::<usize>();
        if total > 1000 {
            return Err(invalid("通用和所有专题词库合计最多 1000 条。"));
        }
        let mut vocabulary = self.universal.compile()?;
        let mut names = HashSet::new();
        let mut found = self.active_group.is_none();
        for (i, group) in self.groups.iter().enumerate() {
            let name = &group.name;
            if name.is_empty()
                || name != name.trim()
                || name.chars().count() > 32
                || name
                    .chars()
                    .any(|c| c.is_control() || "\u{2028}\u{2029}".contains(c))
                || matches!(name.as_str(), "通用" | "通用词库")
                || !names.insert(name.to_lowercase())
            {
                return Err(invalid(format!(
                    "第 {} 个专题名称无效或重复。请用 1 至 32 字，避开通用词库名称。",
                    i + 1
                )));
            }
            let active = self.active_group.as_ref() == Some(name);
            let mut combined = self.universal.clone();
            combined.entries.extend(group.entries.iter().cloned());
            // Check conflicts even in an inactive subject. Its prompt budget is
            // checked only when selected. Subjects never coexist with each other.
            combined.hints &= active;
            let compiled = combined.compile().map_err(|error| {
                invalid(format!(
                    "通用词库与第 {} 个专题合并后，{}（通用词库有 {} 行）",
                    i + 1,
                    error.message,
                    self.universal.entries.len()
                ))
            })?;
            if active {
                vocabulary = compiled;
                found = true;
            }
        }
        if !found {
            return Err(invalid("请选择已有专题，或只用通用词库。"));
        }
        if self.cues.len() > 32 {
            return Err(invalid("最多设置 32 个场景词。"));
        }
        let mut seen = HashSet::new();
        for (i, cue) in self.cues.iter().enumerate() {
            if !super::valid_word(cue)
                || cue.chars().count() > 32
                || cue.chars().filter(|c| c.is_alphanumeric()).count() < 2
                || !seen.insert(cue)
            {
                return Err(invalid(format!(
                    "第 {} 个场景词无效或重复。请用 2 至 32 字，至少含两个文字或数字。",
                    i + 1
                )));
            }
        }
        if !self.cues.is_empty() && self.universal.enabled {
            let cues = self.cues.clone();
            let when: Arc<lc_asr_pipeline::ContextFilter> =
                Arc::new(move |text| cues.iter().any(|word| super::contains_term(text, word)));
            vocabulary.when = Some(when.clone());
            vocabulary.review_only = self.universal.hints && self.universal.guarded;
            if !vocabulary.context.is_empty() {
                let accept = vocabulary.filter.take();
                vocabulary.filter = Some(Arc::new(move |text| {
                    when(text) && accept.as_ref().is_none_or(|filter| filter(text))
                }));
            }
        }
        Ok(vocabulary)
    }

    /// Checked while holding the desktop command lock. Failed writes never
    /// replace a session's active vocabulary.
    pub(crate) fn persist(&mut self, data: &Path) -> Result<Vocabulary> {
        let current = Self::read(data)?;
        if self.revision != current.revision {
            return Err(ServiceError::new(
                "stale_lexicon",
                "词库已更新，请重新读取后再保存。",
            ));
        }
        let vocabulary = self.compile()?;
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("词库修订号已达上限。"))?;
        config::write_settings(&data.join("asr-lexicon.json"), self, JsonOptions::default())?;
        Ok(vocabulary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> LexiconBook {
        LexiconBook {
            revision: 0,
            cues: vec!["录音".into(), "ASR".into()],
            universal: Lexicon {
                enabled: true,
                hints: true,
                guarded: true,
                entries: vec![Term {
                    standard: "言川软件".into(),
                    alias: "研传软件".into(),
                }],
            },
            active_group: None,
            groups: Vec::new(),
        }
    }

    #[test]
    fn cues_apply_to_prompt_and_rules_with_or_without_hints() {
        let mut book = sample();
        let v = book.compile().unwrap();
        let accept = v.filter.as_ref().unwrap();
        assert!(!accept("本次录音"));
        assert!(!accept("言川软件"));
        assert!(accept("本次录音使用言川软件"));
        assert_eq!(v.fallback_context(), "");
        book.universal.guarded = false;
        let v = book.compile().unwrap();
        let accept = v.filter.as_ref().unwrap();
        assert!(!accept("言川软件"));
        assert!(accept("本次录音"));
        book.universal.hints = false;
        let v = book.compile().unwrap();
        assert!(v.context.is_empty());
        assert_eq!(v.correct("XASR 研传软件"), None);
        assert_eq!(v.correct("ASR_test 研传软件"), None);
        assert_eq!(v.correct("ASR 研传软件").as_deref(), Some("ASR 言川软件"));
        assert_eq!(v.correct("研传软件录音").as_deref(), Some("言川软件录音"));
        book.universal.enabled = false;
        let v = book.compile().unwrap();
        assert!(v.when.is_none());
        assert_eq!(v.correct("研传软件录音"), None);
    }

    #[test]
    fn missing_parts_and_new_revisions_do_not_extend_the_scope_of_a_cue() {
        use crate::lexicon::{ActiveLexicon, Projection};
        use lc_asr_core::Sentence;
        let mut book = sample();
        let active = ActiveLexicon::new(book.compile().unwrap());
        let plans = active.plans();
        let legacy = lc_asr_pipeline::WindowPlan::without_conditions(plans.clone());
        assert!(legacy(0).context.is_empty());
        book.cues.clear();
        active.replace(book.compile().unwrap());
        assert!(plans(0).when.is_some());
        assert!(plans(1).when.is_none());
        assert!(!legacy(1).context.is_empty());
        let mut sentence = Sentence {
            id: 0,
            start_seconds: 0.,
            end_seconds: 3.,
            text: "本次录音。研传软件。".into(),
            segment_ids: vec![0, 1],
            boundary: "end".into(),
        };
        let mut proj = Projection::default();
        assert!(proj.sentence(&active.finish(0), &mut sentence).is_none());
        assert_eq!(sentence.text, "本次录音。研传软件。");
    }
}
