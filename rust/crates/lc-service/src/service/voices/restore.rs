//! Rebuild unconfirmed recommendations only on request. The meeting keeps
//! timing and group relationships, never the cropped audio or embeddings.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Interval {
    id: i64,
    start: f64,
    end: f64,
    score: f32,
    agreement: f32,
    margin: f32,
}

#[derive(Serialize, Deserialize)]
struct Index {
    version: u8,
    model: String,
    source: (String, i64),
    last: (usize, i64),
    groups: BTreeMap<u32, Vec<Interval>>,
    links: BTreeMap<i64, i64>,
    reviewed: BTreeMap<i64, u32>,
}

pub(super) fn index(
    source: &(String, i64),
    picks: &BTreeMap<u32, Vec<Pick>>,
    reviewed: &BTreeMap<i64, u32>,
    samples: &BTreeMap<i64, Sample>,
    entries: &[TranscriptEntry],
) -> Option<String> {
    if picks.is_empty() {
        return None;
    }
    let mut ids = BTreeSet::new();
    let groups = picks
        .iter()
        .map(|(&g, items)| {
            let intervals = items
                .iter()
                .map(|p| {
                    ids.insert(p.clip.id);
                    Interval {
                        id: p.clip.id,
                        start: p.clip.start,
                        end: p.clip.end,
                        score: p.score,
                        agreement: p.agreement,
                        margin: p.margin,
                    }
                })
                .collect();
            (g, intervals)
        })
        .collect();
    let links = samples
        .iter()
        .filter(|(_, s)| ids.contains(&s.id))
        .map(|(&id, s)| (id, s.id))
        .collect();
    let reviewed = reviewed
        .iter()
        .filter(|(_, g)| picks.contains_key(g))
        .map(|(&id, &g)| (id, g))
        .collect();
    serde_json::to_string(&Index {
        version: 1,
        model: lc_voice::MODEL.into(),
        source: source.clone(),
        last: (entries.len(), entries.last()?.id),
        groups,
        links,
        reviewed,
    })
    .ok()
}

// Keep only unconfirmed groups in the same transaction as the enrollment.
pub(super) fn remaining(raw: &str, remaining: &BTreeSet<u32>) -> Result<Option<String>> {
    let mut index: Index = serde_json::from_str(raw).map_err(|_| stale())?;
    index.groups.retain(|g, _| remaining.contains(g));
    if index.groups.is_empty() {
        return Ok(None);
    }
    index.reviewed.retain(|_, g| remaining.contains(g));
    let ids: BTreeSet<_> = index.groups.values().flatten().map(|i| i.id).collect();
    index.links.retain(|_, id| ids.contains(id));
    Ok(Some(serde_json::to_string(&index).map_err(|_| stale())?))
}

fn stale() -> ServiceError {
    err("原录音或会议已变化，请重新识别发言人。")
}

impl Task {
    pub(super) fn restore(&self) -> Result<()> {
        let mut worker =
            Worker::open(&self.exe, &self.model, self.stop.clone()).map_err(|_| model_error())?;
        self.restore_with(&mut worker)
    }

    pub(super) fn restore_with(&self, worker: &mut impl Extractor) -> Result<()> {
        let data = self.store.review_index()?.ok_or_else(stale)?;
        let index: Index = serde_json::from_str(&data).map_err(|_| stale())?;
        let entries = self.store.entries(0, None)?;
        if index.version != 1
            || index.model != lc_voice::MODEL
            || index.groups.len() > 64
            || index.last != (entries.len(), entries.last().ok_or_else(stale)?.id)
        {
            return Err(stale());
        }
        self.message("正在读取原录音…");
        let (pcm, identity) = audio(&self.store, self, &entries)?.ok_or_else(stale)?;
        if identity.as_ref() != Some(&index.source) {
            return Err(stale());
        }
        let mut picks = BTreeMap::new();
        let mut clips = BTreeMap::new();
        let mut progress = self.stage("正在恢复推荐片段");
        let total = index.groups.len() as u32;
        for (i, (group, ranges)) in index.groups.into_iter().enumerate() {
            if group == 0 || !(2..=3).contains(&ranges.len()) {
                return Err(stale());
            }
            let mut items = Vec::new();
            for r in ranges {
                if self.is_set() {
                    return Err(err("已停止恢复推荐片段"));
                }
                if r.start < 0.
                    || r.end <= r.start
                    || r.end - r.start > 5.001
                    || r.end > pcm.len() as f64 / 16000. + 0.02
                    || clips.contains_key(&r.id)
                {
                    return Err(stale());
                }
                let raw = crop(pcm.for_clip(r.id), r.start, r.end);
                let clip = sample(worker, r.id, r.start, r.end, raw, false)?.ok_or_else(stale)?;
                clips.insert(r.id, as_pcm(raw));
                items.push(Pick {
                    clip,
                    score: r.score,
                    agreement: r.agreement,
                    margin: r.margin,
                });
            }
            if self.bank.enrollment_conflict(&items).is_none() {
                picks.insert(group, items);
            }
            progress(i as u32 + 1, total);
        }
        let ids: BTreeSet<_> = picks.values().flatten().map(|p| p.clip.id).collect();
        clips.retain(|id, _| ids.contains(id));
        self.commit(false, |_| {
            if self.store.review_index()?.as_deref() != Some(data.as_str()) {
                return Err(stale());
            }
            self.update(|job| {
                job.picks = picks;
                job.clips = clips;
                job.split = pcm.system.is_some();
                job.reviewed = index.reviewed;
                job.restored_links = index.links;
                // A cropped preview is not an observation of a full utterance.
                job.by_entry.clear();
                job.status = match job.picks.len() {
                    0 => "没有待保存的推荐片段".into(),
                    n => format!("已恢复 {n} 组推荐片段"),
                };
            });
            Ok(())
        })
    }
}
