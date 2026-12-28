//! Model-independent matching, enrolment and conservative speaker adaptation.
mod cluster;
pub mod turns;
pub mod worker;
pub use cluster::cluster;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub const MODEL: &str = "3dspeaker-campplus-cn-192-sherpa-2.0.4";
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return -1.;
    }
    a.iter()
        .zip(b)
        .map(|(x, y)| x * y)
        .sum::<f32>()
        .clamp(-1., 1.)
}
pub fn normalize(v: &mut [f32]) -> bool {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm < 1e-9 {
        return false;
    }
    for x in v {
        *x /= norm
    }
    true
}
pub fn quality(pcm: &[f32]) -> (f32, f32) {
    if pcm.iter().any(|x| !x.is_finite()) {
        return (0., 0.);
    }
    let mut db: Vec<_> = pcm
        .chunks_exact(320)
        .map(|c| {
            let m = c.iter().sum::<f32>() / 320.;
            10. * (c.iter().map(|x| (x - m).powi(2)).sum::<f32>() / 320. + 1e-12).log10()
        })
        .collect();
    if db.is_empty() || !db.iter().all(|x| x.is_finite()) {
        return (0., 0.);
    }
    db.sort_by(f32::total_cmp);
    let percentile = |p: f32| {
        let r = p * (db.len() - 1) as f32;
        let i = r as usize;
        db[i] + (db[r.ceil() as usize] - db[i]) * r.fract()
    };
    let high = percentile(0.9);
    let low = percentile(0.1);
    let active = &db[db.partition_point(|&x| x < (high - 27.).max(-55.))..];
    if active.is_empty() {
        return (0., 0.);
    }
    let n = active.len() as f32;
    let m = active.iter().sum::<f32>() / n;
    let std = (active.iter().map(|x| (x - m).powi(2)).sum::<f32>() / n).sqrt();
    let clip = pcm.iter().filter(|v| v.abs() >= 0.995).count() as f32 / pcm.len() as f32;
    let q = ((high + 55.) / 22.).clamp(0., 1.)
        * (0.6 * ((high - low - 2.) / 14.).clamp(0., 1.) + 0.4 * ((13. - std) / 7.).clamp(0., 1.))
        * (1. - clip * 80.).max(0.);
    (n * 0.02, q)
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub id: i64,
    pub start: f64,
    pub end: f64,
    pub seconds: f32,
    pub quality: f32,
    pub vector: Vec<f32>,
    pub overlap: bool,
}
impl Sample {
    pub fn clear(&self) -> bool {
        !self.overlap && self.seconds >= 1.5 && self.quality >= 0.55 && self.valid()
    }
    fn valid(&self) -> bool {
        self.start >= 0.
            && self.end.is_finite()
            && self.end > self.start
            && self.seconds.is_finite()
            && self.seconds > 0.
            && self.seconds as f64 <= self.end - self.start + 0.05
            && (0.0..=1.).contains(&self.quality)
            && self.vector.len() == 192
            && self.vector.iter().all(|v| v.is_finite())
            && (self.vector.iter().map(|x| x * x).sum::<f32>() - 1.).abs() < 0.001
    }
    fn seed(&self) -> bool {
        self.clear() && self.seconds >= 2. && self.quality >= 0.65
    }
    pub fn independent(&self, x: &Self) -> bool {
        self.end + 30. <= x.start || x.end + 30. <= self.start
    }
    pub fn similarity(&self, x: &Self) -> f32 {
        dot(&self.vector, &x.vector)
    }
}
#[derive(Clone)]
pub struct Pick {
    pub clip: Sample,
    pub score: f32,
    pub agreement: f32,
    pub margin: f32,
}
fn seed_score(s: &Sample, agreement: f32, margin: f32) -> f32 {
    45. * agreement
        + 20. * (margin / 0.32).min(1.)
        + 25. * s.quality
        + 10. * (s.seconds / 4.).min(1.)
}

pub fn suggest(groups: &BTreeMap<u32, Vec<Sample>>) -> BTreeMap<u32, Vec<Pick>> {
    rank_seeds(groups, false)
}

/// Prefer well separated samples. Short turns may be used only for explicit
/// enrollment, with the stronger similarity required by enroll_selected.
pub fn suggest_for_library(groups: &BTreeMap<u32, Vec<Sample>>) -> BTreeMap<u32, Vec<Pick>> {
    let mut picks = suggest(groups);
    if picks.len() < groups.len() {
        for (group, choices) in rank_seeds(groups, true) {
            picks.entry(group).or_insert(choices);
        }
    }
    picks
}

fn rank_seeds(groups: &BTreeMap<u32, Vec<Sample>>, nearby: bool) -> BTreeMap<u32, Vec<Pick>> {
    let compatible = |s: &Sample, x: &Sample| {
        s.independent(x) || (nearby && s.id != x.id && (s.end <= x.start || x.end <= s.start))
    };
    let mut ranked = BTreeMap::new();
    for (&g, pool) in groups {
        let mut items = vec![];
        for s in pool.iter().filter(|s| s.seed()) {
            let mut scores: Vec<_> = pool
                .iter()
                .filter(|x| x.seed() && compatible(s, x))
                .map(|x| s.similarity(x))
                .filter(|&t| t < 0.995)
                .collect();
            if scores.is_empty() {
                continue;
            }
            scores.sort_by(f32::total_cmp);
            let a = scores[(scores.len() - 1) / 2];
            if a >= 0.50 {
                items.push((a, s))
            }
        }
        items.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.start.total_cmp(&b.1.start)));
        ranked.insert(g, items);
    }
    let mut out = BTreeMap::new();
    for (&g, items) in &ranked {
        let mut choices = vec![];
        for &(agreement, s) in items {
            let margin = agreement
                - ranked
                    .iter()
                    .filter(|(id, _)| **id != g)
                    .filter_map(|(id, v)| {
                        v.first().map(|(_, x)| *x).or_else(|| {
                            groups[id]
                                .iter()
                                .filter(|r| r.seed())
                                .max_by(|a, b| a.quality.total_cmp(&b.quality))
                        })
                    })
                    .map(|x| s.similarity(x))
                    .fold(0., f32::max);
            if margin < 0.08 {
                continue;
            }
            let score = seed_score(s, agreement, margin);
            choices.push(Pick {
                clip: s.clone(),
                score,
                agreement,
                margin,
            })
        }
        choices.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.clip.start.total_cmp(&b.clip.start))
        });
        let mut picked: Vec<Pick> = vec![];
        for p in choices {
            if picked.iter().all(|q| {
                let min = if p.clip.independent(&q.clip) {
                    0.50
                } else {
                    0.60
                };
                compatible(&p.clip, &q.clip) && (min..0.995).contains(&p.clip.similarity(&q.clip))
            }) {
                picked.push(p);
                if picked.len() == 3 {
                    break;
                }
            }
        }
        if picked.len() >= 2 {
            out.insert(g, picked);
        }
    }
    out
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub meeting: String,
    pub sample: Sample,
    pub score: f32,
    pub core: bool,
    pub support: BTreeSet<String>,
    pub corrected: bool,
}
impl Entry {
    pub fn trusted(&self) -> bool {
        self.core || self.support.len() >= 2
    }
    pub fn total(&self) -> f32 {
        self.score + 5. * self.support.len() as f32
    }
    fn utility(&self, pool: &[Self]) -> f32 {
        self.total()
            - 40.
                * (pool
                    .iter()
                    .filter(|r| r.meeting != self.meeting || r.sample.id != self.sample.id)
                    .map(|r| r.sample.similarity(&self.sample))
                    .fold(0., f32::max)
                    - 0.75)
                    .max(0.)
    }
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    pub samples: Vec<Entry>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Bank {
    pub people: BTreeMap<String, Person>,
    pub processed: BTreeSet<String>,
    pub latest: String,
}
#[derive(Clone, Default)]
pub struct Match {
    pub person: String,
    pub score: f32,
    pub similarity: f32,
    pub margin: f32,
    pub strong: bool,
    pub eligible: bool,
}
pub fn score(s: &Sample, sim: f32, gap: f32) -> f32 {
    35. * ((sim - 0.25) / 0.55).clamp(0., 1.)
        + 25. * (gap / 0.32).clamp(0., 1.)
        + 20. * s.quality
        + 10. * (s.seconds / 4.).min(1.)
}
fn retain(pool: &mut Vec<Entry>, v: Entry, limit: usize) -> bool {
    if pool.len() < limit {
        pool.push(v);
        return true;
    }
    if let Some((i, old)) = pool
        .iter()
        .enumerate()
        .filter(|(_, x)| !x.core && x.total() + 2. <= v.total())
        .min_by(|(_, a), (_, b)| a.utility(pool).total_cmp(&b.utility(pool)))
    {
        let before = old.utility(pool);
        let mut test = pool.clone();
        test[i] = v;
        if test[i].utility(&test) >= before + 2. {
            *pool = test;
            return true;
        }
    }
    false
}
impl Bank {
    /// Keep explicit enrolment and the review shortlist on the same identity boundary.
    pub fn enrollment_conflict(&self, picks: &[Pick]) -> Option<&str> {
        let matches: Vec<_> = picks.iter().map(|p| self.identify(&p.clip)).collect();
        self.people.iter().find_map(|(id, person)| {
            let mut hits = 0;
            for (pick, m) in picks.iter().zip(&matches) {
                if (m.strong && m.person == *id)
                    || person
                        .samples
                        .iter()
                        .any(|e| e.sample.similarity(&pick.clip) >= 0.995)
                {
                    return Some(person.name.as_str());
                }
                if person
                    .samples
                    .iter()
                    .any(|e| e.core && e.sample.similarity(&pick.clip) >= 0.50)
                {
                    hits += 1;
                }
            }
            (hits >= 2).then_some(person.name.as_str())
        })
    }

    pub fn enroll(&mut self, id: String, name: String, meeting: &str, picks: &[Pick]) -> bool {
        self.insert_core(id, name, meeting, picks, true)
    }

    /// Deliberately selected excerpts can be adjacent (e.g. a short microphone
    /// recording). They are a single source, never independent support votes.
    pub fn enroll_selected(
        &mut self,
        id: String,
        name: String,
        source: &str,
        samples: &[Sample],
    ) -> Result<(), &'static str> {
        if !(2..=3).contains(&samples.len()) || samples.iter().any(|s| !s.seed()) {
            return Err("请选择 2～3 段清晰的发言，每段至少包含 2 秒人声。");
        }
        let mut picks = Vec::new();
        for (i, s) in samples.iter().enumerate() {
            let mut agreement = 1_f32;
            for (j, other) in samples.iter().enumerate() {
                if i == j {
                    continue;
                }
                let similarity = s.similarity(other);
                if s.id == other.id
                    || (s.start < other.end && other.start < s.end)
                    || similarity >= 0.995
                {
                    return Err("片段重复或时间重叠，请选择不同的发言。");
                }
                let minimum = if s.independent(other) { 0.50 } else { 0.60 };
                if similarity < minimum {
                    return Err("所选片段的声音差异较大，请试听并选择同一人的发言。");
                }
                agreement = agreement.min(similarity);
            }
            let margin = agreement - self.identify(s).similarity.max(0.);
            picks.push(Pick {
                clip: s.clone(),
                score: seed_score(s, agreement, margin),
                agreement,
                margin,
            });
        }
        if self.enrollment_conflict(&picks).is_some() || picks.iter().any(|p| p.margin < 0.08) {
            return Err("所选声音与已有声纹相似，请核对声纹库中的姓名或更换片段。");
        }
        if !self.insert_core(id, name, source, &picks, false) {
            return Err("声纹库中已有同名记录，请使用其他姓名。");
        }
        Ok(())
    }

    fn insert_core(
        &mut self,
        id: String,
        name: String,
        meeting: &str,
        picks: &[Pick],
        require_spacing: bool,
    ) -> bool {
        if name.trim().is_empty()
            || self.people.contains_key(&id)
            || self
                .people
                .values()
                .any(|p| p.name.to_lowercase() == name.to_lowercase())
            || !(2..=3).contains(&picks.len())
            || self.enrollment_conflict(picks).is_some()
        {
            return false;
        }
        for (i, p) in picks.iter().enumerate() {
            if !p.clip.seed()
                || p.margin < 0.08
                || p.agreement < 0.5
                || picks[..i].iter().any(|q| {
                    (require_spacing && !p.clip.independent(&q.clip))
                        || !(0.5..0.995).contains(&p.clip.similarity(&q.clip))
                })
            {
                return false;
            }
        }
        let samples = picks
            .iter()
            .map(|p| Entry {
                meeting: meeting.into(),
                sample: p.clip.clone(),
                score: p.score,
                core: true,
                support: BTreeSet::new(),
                corrected: false,
            })
            .collect();
        self.people.insert(id, Person { name, samples });
        self.processed.insert(meeting.into());
        true
    }
    pub fn identify(&self, s: &Sample) -> Match {
        let mut ranking = vec![];
        for (id, p) in &self.people {
            let mut core = 0f32;
            let mut best = 0f32;
            for r in p.samples.iter().filter(|r| r.trusted()) {
                let sim = s.similarity(&r.sample);
                if r.core {
                    core = core.max(sim)
                }
                best = best.max(sim);
            }
            ranking.push((0.6 * core + 0.4 * best, id, core));
        }
        ranking.sort_by(|a, b| b.0.total_cmp(&a.0));
        let Some(&(similarity, id, core)) = ranking.first() else {
            return Match::default();
        };
        let margin = similarity - ranking.get(1).map_or(0., |r| r.0);
        let score = score(s, similarity, margin);
        let strong = s.clear() && core >= 0.50 && margin >= 0.10 && score >= 65.;
        let eligible = strong
            && !self
                .people
                .values()
                .flat_map(|p| &p.samples)
                .any(|e| e.trusted() && s.similarity(&e.sample) >= 0.995);
        let person = if !s.overlap && core >= 0.31 && similarity >= 0.31 && margin >= 0.05 {
            id.clone()
        } else {
            String::new()
        };
        Match {
            person,
            score,
            similarity,
            margin,
            strong,
            eligible,
        }
    }

    /// Revoke evidence at meeting granularity, including votes for older candidates.
    pub fn retract(&mut self, meeting: &str) {
        self.retract_people(meeting, &self.people.keys().cloned().collect())
    }
    pub fn retract_people(&mut self, meeting: &str, people: &BTreeSet<String>) {
        for (k, p) in &mut self.people {
            if !people.contains(k) {
                continue;
            }
            p.samples.retain(|e| e.core || e.meeting != meeting);
            for e in &mut p.samples {
                e.support.remove(meeting);
            }
            let mut pending: Vec<_> = p.samples.iter().filter(|e| !e.trusted()).cloned().collect();
            pending.sort_by(|a, b| b.total().total_cmp(&a.total()));
            p.samples.retain(Entry::trusted);
            p.samples.extend(pending.into_iter().take(4));
        }
    }
    /// Both automatic and corrected evidence must independently qualify.
    pub fn learning_match(&self, s: &Sample, target: Option<&str>) -> Option<Match> {
        if !s.clear() {
            return None;
        }
        let m = self.identify(s);
        (m.eligible
            && target.is_none_or(|id| id == m.person)
            && self
                .people
                .values()
                .flat_map(|p| &p.samples)
                .all(|e| e.sample.similarity(s) < 0.995))
        .then_some(m)
    }

    /// A late correction can nominate one clean example but never cast a second vote.
    pub fn nominate(&mut self, id: &str, meeting: &str, s: &Sample) -> bool {
        if !self.processed.contains(meeting) {
            return false;
        }
        let Some(m) = self.learning_match(s, Some(id)) else {
            return false;
        };
        let Some(p) = self.people.get_mut(id) else {
            return false;
        };
        if p.samples
            .iter()
            .any(|e| e.meeting == meeting && e.trusted())
        {
            return false;
        }
        let candidate = Entry {
            meeting: meeting.into(),
            sample: s.clone(),
            score: m.score,
            core: false,
            support: BTreeSet::new(),
            corrected: true,
        };
        let mut pool: Vec<_> = p.samples.iter().filter(|e| !e.trusted()).cloned().collect();
        if let Some(i) = pool.iter().position(|e| e.meeting == meeting) {
            let old = &pool[i];
            if candidate.total() < old.total() + 2. {
                return false;
            }
            let before = old.utility(&pool);
            pool[i] = candidate;
            if pool[i].utility(&pool) < before + 2. {
                return false;
            }
        } else if !retain(&mut pool, candidate, 4) {
            return false;
        }
        p.samples.retain(Entry::trusted);
        p.samples.extend(pool);
        true
    }
    /// Only distinct, chronological sessions may vote. Manual corrections can
    /// nominate a clear sample but cannot bypass the two later supporting sessions.
    pub fn finish(
        &mut self,
        meeting: &str,
        date: &str,
        evidence: &[(Sample, Option<String>)],
    ) -> bool {
        if self.processed.contains(meeting) || date <= self.latest.as_str() {
            return false;
        }
        let mut per: BTreeMap<String, Vec<(Sample, f32, bool)>> = BTreeMap::new();
        for (s, manual) in evidence {
            if let Some(m) = self.learning_match(s, manual.as_deref()) {
                per.entry(m.person)
                    .or_default()
                    .push((s.clone(), m.score, manual.is_some()));
            }
        }
        // Recheck pending corrections from older snapshots before giving them new votes.
        let reviewed: BTreeMap<_, _> = per
            .keys()
            .map(|k| {
                let checks: BTreeMap<_, _> = self.people[k]
                    .samples
                    .iter()
                    .filter(|e| e.corrected && !e.trusted())
                    .map(|e| (e.meeting.clone(), self.identify(&e.sample)))
                    .collect();
                (k.clone(), checks)
            })
            .collect();
        for (id, items) in per {
            let p = self.people.get_mut(&id).unwrap();
            let (mut trusted, others): (Vec<_>, Vec<_>) =
                p.samples.drain(..).partition(Entry::trusted);
            let mut pending = vec![];
            for mut e in others {
                if let Some(m) = reviewed[&id].get(&e.meeting) {
                    if !m.eligible || m.person != id {
                        pending.push(e);
                        continue;
                    }
                    e.score = m.score;
                }
                if items
                    .iter()
                    .any(|(s, _, _)| (0.60..0.995).contains(&s.similarity(&e.sample)))
                {
                    e.support.insert(meeting.into());
                }
                if e.trusted() {
                    retain(&mut trusted, e, 10);
                } else {
                    pending.push(e)
                }
            }
            let Some((s, v, corrected)) = items
                .into_iter()
                .filter(|(s, _, _)| {
                    trusted
                        .iter()
                        .chain(&pending)
                        .all(|e| e.sample.similarity(s) < 0.995)
                })
                .max_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)))
            else {
                trusted.extend(pending);
                p.samples = trusted;
                continue;
            };
            retain(
                &mut pending,
                Entry {
                    meeting: meeting.into(),
                    sample: s,
                    score: v,
                    corrected,
                    core: false,
                    support: BTreeSet::new(),
                },
                4,
            );
            trusted.extend(pending);
            p.samples = trusted;
        }
        self.latest = date.into();
        self.processed.insert(meeting.into());
        true
    }
}
