use lc_asr_pipeline::{WindowContext, WindowPlan, WindowPlans};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

use super::Vocabulary;

struct State {
    current: Arc<Vocabulary>,
    windows: HashMap<u64, Arc<Vocabulary>>,
    changes: HashMap<u64, (String, String)>,
}

/// Each task gets an independent cache. Keep one edition per in-flight
/// window, including the gap between native recognition and event delivery.
#[derive(Clone)]
pub(crate) struct ActiveLexicon(Arc<Mutex<State>>);

impl ActiveLexicon {
    pub fn new(vocabulary: Vocabulary) -> Self {
        Self(Arc::new(Mutex::new(State {
            current: Arc::new(vocabulary),
            windows: HashMap::new(),
            changes: HashMap::new(),
        })))
    }

    pub fn replace(&self, vocabulary: Vocabulary) {
        self.0.lock().current = Arc::new(vocabulary);
    }

    pub fn current(&self) -> Arc<Vocabulary> {
        self.0.lock().current.clone()
    }

    pub fn for_window(&self, id: u64) -> Arc<Vocabulary> {
        let mut state = self.0.lock();
        let current = state.current.clone();
        state.windows.entry(id).or_insert(current).clone()
    }

    pub fn finish(&self, id: u64) -> Arc<Vocabulary> {
        let mut state = self.0.lock();
        state.changes.remove(&id);
        state
            .windows
            .remove(&id)
            .unwrap_or_else(|| state.current.clone())
    }

    pub fn first_pass(&self, id: u64, accepted: &str) -> Option<String> {
        let mut state = self.0.lock();
        if state.changes.get(&id)?.1 != accepted { return None; }
        state.changes.remove(&id).map(|pair|pair.0)
    }

    pub fn plans(&self) -> Arc<WindowPlans> {
        let active = self.clone();
        Arc::new(move |id| {
            let vocabulary = active.for_window(id);
            // A partial and the final decode may share an id. Discard any
            // partial variant, including when the new pass is silent.
            let changed = if vocabulary.when.is_some() && !vocabulary.context.is_empty() {
                active.0.lock().changes.remove(&id);
                let owner = active.clone();
                let callback: Arc<lc_asr_pipeline::PromptChange> =
                    Arc::new(move |before, after| {
                        owner
                            .0
                            .lock()
                            .changes
                            .insert(id, (before.to_owned(), after.to_owned()));
                    });
                Some(callback)
            } else {
                None
            };
            WindowPlan {
                final_only: vocabulary.review_only,
                changed,
                when: vocabulary.when.clone(),
                prompt: WindowContext {
                    context: vocabulary.context.clone(),
                    filter: vocabulary.filter.clone(),
                },
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexicon::{Lexicon, Projection, Term};
    use lc_asr_core::{Segment, Sentence};

    fn compiled(word: &str) -> Vocabulary {
        Lexicon {
            enabled: true,
            hints: true,
            guarded: true,
            entries: vec![Term {
                standard: word.into(),
                alias: "模拟易错词".into(),
            }],
        }
        .compile()
        .unwrap()
    }

    #[test]
    fn cue_alternatives_follow_only_the_final_decode_and_join_the_right_parts() {
        let mut v = compiled("正确写法");
        v.when = Some(Arc::new(|_| true));
        let active = ActiveLexicon::new(v);
        let plans = active.plans();
        let mut projection = Projection::default();
        plans(0).changed.unwrap()("旧的临时读法", "开头");
        let _confirmed = plans(0);
        assert!(active.first_pass(0, "开头").is_none());
        plans(1).changed.unwrap()("无提示读法", "模拟易错词");
        for (id, text) in [(0, "开头"), (1, "模拟易错词"), (2, "结尾")] {
            let mut segment = Segment::new(id, 0., 1., text);
            let first = active.first_pass(id, text);
            projection.segment(&active.finish(id), &mut segment, first);
        }
        let mut sentence = Sentence {
            id: 0,
            start_seconds: 0.,
            end_seconds: 3.,
            text: "开头模拟易错词结尾".into(),
            segment_ids: vec![0, 1, 2],
            boundary: "end".into(),
        };
        assert_eq!(
            projection.first_pass(&sentence).as_deref(),
            Some("开头无提示读法结尾")
        );
        let raw = projection.sentence(&active.current(), &mut sentence);
        assert_eq!(raw.as_deref(), Some("开头模拟易错词结尾"));
        assert_eq!(sentence.text, "开头正确写法结尾");
        assert!(projection.first_pass(&sentence).is_none());
        assert!(active.0.lock().changes.is_empty());
        plans(3).changed.unwrap()("上一段", "不同结果");
        assert!(active.first_pass(3, "已被修订").is_none());
        assert_eq!(active.first_pass(3, "不同结果").as_deref(), Some("上一段"));
    }

    #[test]
    fn revisions_pin_hint_filter_and_rule_until_final_and_join_with_unmodified_parts() {
        let active = ActiveLexicon::new(compiled("旧专题词"));
        let plans = active.plans();
        let resolve = move |id| plans(id).prompt;
        let mut projection = Projection::default();
        let first = resolve(0);
        active.replace(compiled("新专题词"));
        assert_eq!(resolve(0).context, first.context);
        assert!(first.filter.unwrap()("旧专题词"));
        assert!(!resolve(0).filter.unwrap()("新专题词"));
        assert!(resolve(1).context.contains("新专题词"));
        active.replace(Vocabulary::default());
        assert!(resolve(2).context.is_empty());
        for (id, want) in [(0, "旧专题词"), (1, "新专题词"), (2, "模拟易错词")] {
            let mut segment = Segment::new(id, 0., 1., "模拟易错词");
            let raw = projection.segment(&active.finish(id), &mut segment, None);
            assert_eq!(raw.is_some(), id != 2);
            assert_eq!(segment.text, want);
        }
        let mut sentence = Sentence {
            id: 0,
            start_seconds: 0.,
            end_seconds: 3.,
            text: "模拟易错词".repeat(3),
            segment_ids: vec![0, 1, 2],
            boundary: "end".into(),
        };
        let original = projection
            .sentence(&active.current(), &mut sentence)
            .unwrap();
        assert_eq!(original, "模拟易错词".repeat(3));
        assert_eq!(sentence.text, "旧专题词新专题词模拟易错词");
        assert!(active.0.lock().windows.is_empty());
    }
}
