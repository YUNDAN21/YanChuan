//! Derive text and per-recording speaker annotations from the same final ASR windows.
use std::collections::BTreeMap;
use std::sync::Arc;

use lc_asr_core::TurnObserver;
use lc_asr_segment::{SpeakerFeatures, SpeakerTracker};
use lc_capture::{AudioSource, SourceTimeline};
use lc_meetings::store::TurnSource;
use parking_lot::Mutex;

use crate::lexicon::{ActiveLexicon, Projection};

#[derive(Default)]
struct Turns {
    tracker: SpeakerTracker,
    pcm: BTreeMap<u64, Vec<f32>>,
    pending: BTreeMap<u64, u32>,
    features: BTreeMap<u64, SpeakerFeatures>,
}

pub(crate) struct SessionProjection<'a> {
    pub vocabulary: &'a ActiveLexicon,
    pub spelling: Projection,
    turns: Option<Arc<Mutex<Turns>>>,
    pub voice: bool,
    pub defer_groups: bool,
    pub sources: Option<Arc<SourceTimeline>>,
}

impl<'a> SessionProjection<'a> {
    pub fn new(vocabulary: &'a ActiveLexicon, speakers: bool) -> Self {
        Self {
            vocabulary,
            spelling: Projection::default(),
            turns: speakers.then(Arc::default),
            voice: false,
            defer_groups: false,
            sources: None,
        }
    }

    pub fn sentence(&mut self, sentence: &mut lc_asr_core::Sentence) -> Option<String> {
        // Some third-party runtimes emit a final sentence without a Final event.
        let fallback = sentence
            .segment_ids
            .first()
            .map(|id| self.vocabulary.finish(*id))
            .unwrap_or_else(|| self.vocabulary.current());
        self.spelling.sentence(&fallback, sentence)
    }

    pub fn route(&self, ids: &[u64]) -> Option<AudioSource> {
        self.sources.as_ref()?.route(*ids.first()?)
    }

    pub fn live_speaker(
        &self,
        ids: &[u64],
        start: f64,
        end: f64,
    ) -> (Option<u32>, Option<TurnSource>) {
        let Some(turns) = self.turns.as_ref() else {
            return (None, None);
        };
        let source = self
            .sources
            .as_ref()
            .and_then(|timeline| self.route(ids).or_else(|| timeline.classify(start, end)));
        let (channel, origin) = match source {
            Some(AudioSource::Microphone) => (1, Some(TurnSource::Microphone)),
            Some(AudioSource::System) => (2, Some(TurnSource::System)),
            Some(AudioSource::Mixed) => (0, Some(TurnSource::Mixed)),
            None => (0, None),
        };
        let mut state = turns.lock();
        let uncertain =
            source.is_none() && self.sources.as_ref().is_some_and(|t| t.has_observations());
        if uncertain {
            for id in ids {
                state.pcm.remove(id);
            }
        }
        let group = match ids {
            [id] if source != Some(AudioSource::Mixed) && !uncertain => state
                .features
                .remove(id)
                .and_then(|f| state.tracker.assign(f, channel)),
            _ => None,
        };
        if let Some(last) = ids.last() {
            let split = self.sources.as_ref().is_some_and(|s| s.is_split());
            state
                .features
                .retain(|id, _| id > last || (split && id % 2 != last % 2));
        }
        (Some(group.unwrap_or(0)), origin)
    }

    pub fn turn_observer(&mut self, live: bool) -> Option<Arc<TurnObserver>> {
        let shared = self.turns.clone()?;
        if live {
            self.sources = Some(Arc::default());
        }
        let voice = self.voice;
        let defer_groups = self.defer_groups;
        Some(Arc::new(move |id, pcm, replay| {
            let mut turns = shared.lock();
            if voice && !replay && (8000..=960000).contains(&pcm.len()) {
                turns.pcm.insert(id, pcm.to_vec());
                while turns.pcm.len() > 128 {
                    turns.pcm.pop_first();
                }
            }
            if live {
                // The finalizer will group only the resolved turns.
                if defer_groups {
                    return;
                }
                // Sentence timestamps arrive after this observer. Keep only the
                // descriptor until we know which source to match against.
                if !replay && let Some(feature) = turns.tracker.extract(pcm) {
                    turns.features.insert(id, feature);
                    if turns.features.len() > 64 {
                        turns.features.pop_first();
                    }
                }
                return;
            }
            let group = turns.tracker.observe(pcm);
            if !replay && let Some(group) = group {
                turns.pending.insert(id, group);
            }
        }))
    }

    pub fn take_voice(&self, ids: &[u64]) -> Option<Vec<f32>> {
        let [id] = ids else { return None };
        self.turns.as_ref()?.lock().pcm.remove(id)
    }

    pub fn speaker(&self, ids: &[u64]) -> Option<u32> {
        let mut state = self.turns.as_ref()?.lock();
        // A custom runtime may not implement turn observation. Never infer a
        // person from the transcription, the roster, or the order of events.
        let group = match ids {
            [id] => state.pending.remove(id).unwrap_or(0),
            _ => 0,
        };
        if let Some(last) = ids.last() {
            state.pending.retain(|id, _| id > last);
        }
        Some(group)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_sources_are_timed_and_never_inferred_for_files() {
        let vocab = ActiveLexicon::new(Default::default());
        let mut projection = SessionProjection::new(&vocab, true);
        let observe = projection.turn_observer(true).unwrap();
        let timeline = projection.sources.clone().unwrap();
        let a = vec![0.15; 16_000];
        let quiet = vec![0.; 16_000];
        timeline.record(0., &a, &quiet);
        timeline.record(1., &quiet, &a);
        timeline.record(2., &a, &a);
        for id in 0..3 {
            observe(id, &a, false);
        }
        for (i, expected) in [
            TurnSource::Microphone,
            TurnSource::System,
            TurnSource::Mixed,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                projection.live_speaker(&[i as u64], i as f64, i as f64 + 1.),
                (Some(0), Some(expected))
            );
        }
        let mut file = SessionProjection::new(&vocab, true);
        file.turn_observer(false).unwrap()(0, &a, false);
        assert!(file.sources.is_none());
        assert_eq!(file.speaker(&[0]), Some(0));
        let mut disabled = SessionProjection::new(&vocab, false);
        assert!(disabled.turn_observer(true).is_none());
        assert!(disabled.sources.is_none());
    }
}
