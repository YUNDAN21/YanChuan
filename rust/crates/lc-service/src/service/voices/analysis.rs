use super::*;
// Sort once. The prefix maximum excludes expired intervals even for nested speech.
pub(super) struct Intervals {
    order: Vec<usize>,
    ends: Vec<f64>,
}
impl Intervals {
    pub(super) fn new(rows: &[Sample]) -> Self {
        let mut order: Vec<_> = (0..rows.len()).collect();
        order.sort_by(|&i, &j| rows[i].start.total_cmp(&rows[j].start));
        let mut end = f64::NEG_INFINITY;
        let ends = order
            .iter()
            .map(|&i| {
                end = end.max(rows[i].end);
                end
            })
            .collect();
        Self { order, ends }
    }
    pub(super) fn mixed(
        &self,
        entries: &[TranscriptEntry],
        rows: &[Sample],
        original: &Speakers,
        stop: &dyn Cancellation,
    ) -> Result<BTreeSet<usize>> {
        let mut mixed = BTreeSet::new();
        for e in entries {
            if original.sources.get(&e.id) == Some(&TurnSource::Mixed) {
                if stop.is_set() {
                    return Err(err("已停止识别发言人"));
                }
                mixed.extend(self.intersect(rows, e));
            }
        }
        Ok(mixed)
    }
    fn intersect<'a>(
        &'a self,
        rows: &'a [Sample],
        e: &TranscriptEntry,
    ) -> impl Iterator<Item = usize> + 'a {
        let start = e.start_seconds;
        let end = e.end_seconds;
        let first = self.ends.partition_point(|&t| t <= start);
        self.order[first..]
            .iter()
            .copied()
            .take_while(move |&i| rows[i].start < end)
            .filter(move |&i| rows[i].end > start)
    }
}
fn align(
    entries: &[TranscriptEntry],
    rows: &[Sample],
    ids: &[u32],
    intervals: &Intervals,
    split: bool,
    conflicts: &mut BTreeSet<i64>,
    stopped: impl Fn() -> bool,
) -> Result<BTreeMap<i64, (u32, usize)>> {
    let mut result = BTreeMap::new();
    for e in entries {
        let mut times = BTreeMap::<u32, (f64, f64, usize, f64)>::new();
        if stopped() {
            return Err(err("已停止识别发言人"));
        }
        for i in intervals.intersect(rows, e) {
            let (r, g) = (&rows[i], ids[i]);
            if split && lane(e) != Some((r.id & 1) as usize) {
                continue;
            }
            let a = r.start.max(e.start_seconds);
            let b = r.end.min(e.end_seconds);
            if b <= a {
                continue;
            }
            let t = times.entry(g).or_default();
            t.0 += (b - a.max(t.1)).max(0.);
            t.1 = t.1.max(b);
            if b - a > t.3 {
                t.2 = i;
                t.3 = b - a
            }
        }
        let mut rank: Vec<_> = times.into_iter().collect();
        rank.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
        if let Some(&(g, (top, _, index, _))) = rank.first() {
            let half = (e.end_seconds - e.start_seconds) * 0.5;
            if rank.get(1).is_some_and(|r| r.1.0 >= top * 0.6) {
                // A tie is negative evidence only when both speakers together
                // account for a substantial part of this turn.
                if top + 1e-6 >= half {
                    conflicts.insert(e.id);
                }
            } else if top > half {
                result.insert(e.id, (g, index));
            }
        }
    }
    Ok(result)
}
pub(super) fn group_rows(
    entries: &[TranscriptEntry],
    rows: &[Sample],
    pcm: Option<&ReviewAudio>,
    stop: &dyn Cancellation,
) -> Result<Vec<u32>> {
    let split = pcm.is_some_and(|p| p.system.is_some());
    let cached: BTreeMap<_, _> = entries
        .iter()
        .filter_map(|e| Some((e.id, lane(e)?)))
        .collect();
    let mut groups = vec![0; rows.len()];
    let mut offset = 0;
    for channel in 0..2 {
        let selected: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                let route = if split {
                    (r.id & 1) as usize
                } else if pcm.is_none() {
                    cached.get(&r.id).copied().unwrap_or(0)
                } else {
                    0
                };
                route == channel
            })
            .collect();
        if selected.is_empty() {
            continue;
        }
        let vectors = selected
            .iter()
            .map(|(_, r)| r.vector.as_slice())
            .collect::<Vec<_>>();
        let ids = cluster(&vectors, &|| stop.is_set())
            .ok_or_else(|| err("无法区分这场会议的发言人。"))?;
        for ((i, _), id) in selected.into_iter().zip(ids) {
            groups[i] = id + offset
        }
        offset = groups.iter().copied().max().unwrap_or(0);
    }
    Ok(groups)
}

pub(super) fn candidates(
    w: &mut impl Extractor,
    rows: &[Sample],
    groups: &[u32],
    pcm: Option<&ReviewAudio>,
    mixed: &BTreeSet<usize>,
    stop: &dyn Cancellation,
) -> Result<BTreeMap<u32, Vec<Sample>>> {
    let mut pools = BTreeMap::<u32, Vec<usize>>::new();
    for (i, (r, &g)) in rows.iter().zip(groups).enumerate() {
        if !r.overlap && !mixed.contains(&i) && r.end - r.start >= 3. {
            pools.entry(g).or_default().push(i)
        }
    }
    let mut crops = BTreeMap::new();
    for (g, indices) in pools {
        let count = indices.len().min(24);
        let mut clips = vec![];
        for j in 0..count {
            if stop.is_set() {
                return Err(err("已停止识别发言人"));
            }
            let r = &rows[indices[j * (indices.len() - 1) / (count - 1).max(1)]];
            if let Some(pcm) = pcm {
                let center = (r.start + r.end) * 0.5;
                let len = (r.end - r.start - 0.2).min(5.) * 0.5;
                if let Some(s) = sample(
                    w,
                    r.id,
                    center - len,
                    center + len,
                    crop(pcm.for_clip(r.id), center - len, center + len),
                    false,
                )? {
                    clips.push(s);
                }
            } else {
                clips.push(r.clone())
            }
        }
        crops.insert(g, clips);
    }
    Ok(crops)
}

impl Task {
    pub(super) fn analyze(
        &self,
        w: &mut impl Extractor,
        entries: &[TranscriptEntry],
        rows: Vec<Sample>,
        pcm: Option<&ReviewAudio>,
        identity: Option<&(String, i64)>,
    ) -> Result<()> {
        if rows.is_empty() {
            return Err(err("未检测到清晰的发言"));
        }
        self.message("正在按声音分组…");
        let split = pcm.is_some_and(|p| p.system.is_some());
        let groups = group_rows(entries, &rows, pcm, self)?;
        let intervals = Intervals::new(&rows);
        let mut conflicts = BTreeSet::new();
        let map = if pcm.is_some() {
            align(
                entries,
                &rows,
                &groups,
                &intervals,
                split,
                &mut conflicts,
                || self.is_set(),
            )?
        } else {
            // Cached samples already carry the exact entry ID. An overlapping
            // timestamp must not turn a missing cache entry into an observation.
            rows.iter()
                .zip(&groups)
                .enumerate()
                .map(|(i, (r, &g))| (r.id, (g, i)))
                .collect()
        };
        let original = self.store.speakers()?.unwrap_or_default();
        let mixed = intervals.mixed(entries, &rows, &original, self)?;
        let mut picks = if self.anonymous {
            BTreeMap::new()
        } else {
            suggest(&candidates(w, &rows, &groups, pcm, &mixed, self)?)
        };
        let meta = self.store.metadata()?;
        let s = original;
        let revision = s.settings.revision;
        self.message("正在匹配发言人姓名…");
        let matches: Vec<_> = rows
            .iter()
            .map(|r| {
                if self.is_set() {
                    return Err(err("已停止识别发言人"));
                }
                Ok(self.bank.identify(r))
            })
            .collect::<Result<_>>()?;
        {
            let mut votes = BTreeMap::<(u32, String), Vec<&Sample>>::new();
            let mut referenced = BTreeSet::new();
            let mut corrections = BTreeMap::<usize, BTreeSet<String>>::new();
            for (&id, &(_, i)) in &map {
                if s.labels.get(&id).is_some_and(|l| l.reference) {
                    referenced.insert(i);
                }
                if let Some(name) = manual(&s, id) {
                    corrections.entry(i).or_default().insert(name.into());
                }
            }
            for (i, (r, &g)) in rows.iter().zip(&groups).enumerate() {
                if r.overlap || mixed.contains(&i) || corrections.contains_key(&i) {
                    continue;
                }
                if self.is_set() {
                    return Err(err("已停止识别发言人"));
                }
                let m = &matches[i];
                if m.strong {
                    let items = votes.entry((g, m.person.clone())).or_default();
                    if items
                        .iter()
                        .all(|x| !self.is_set() && x.end <= r.start && x.similarity(r) < 0.995)
                    {
                        items.push(r)
                    }
                }
            }
            let mut known = BTreeMap::<u32, String>::new();
            for ((g, who), supporters) in &votes {
                if supporters.len() >= 2
                    && votes.iter().all(|((other, k), v)| {
                        g != other || who == k || supporters.len() > v.len() * 2
                    })
                {
                    known.insert(*g, who.clone());
                }
            }
            picks.retain(|g, items| {
                !known.contains_key(g) && self.bank.enrollment_conflict(items).is_none()
            });
            let mut clips = BTreeMap::new();
            if let Some(pcm) = pcm {
                for p in picks.values().flatten() {
                    let r = &p.clip;
                    clips.insert(r.id, as_pcm(crop(pcm.for_clip(r.id), r.start, r.end)));
                }
            }
            let mut labels = Labels::new();
            let mut evidence = vec![];
            let mut owners = BTreeMap::new();
            let mut used = BTreeSet::new();
            let by_entry: BTreeMap<_, _> = map
                .iter()
                .filter(|(_, (_, i))| !mixed.contains(i) && rows[*i].clear())
                .map(|(&id, &(_, i))| (id, rows[i].clone()))
                .collect();
            let references = if self.anonymous {
                BTreeMap::new()
            } else {
                reference_index(&s)
            };
            for e in entries {
                if self.is_set() {
                    return Err(err("已停止识别发言人"));
                }
                if !map.contains_key(&e.id) {
                    if conflicts.contains(&e.id) {
                        labels.insert(e.id, VoiceLabel::default());
                    }
                    continue;
                }
                let mut l = VoiceLabel::default();
                if let Some(&(g, i)) = map.get(&e.id)
                    && !mixed.contains(&i)
                    && !rows[i].overlap
                {
                    l.group = g;
                    let x = &rows[i];
                    let m = &matches[i];
                    if let Some(p) = self
                        .bank
                        .people
                        .get(&m.person)
                        .filter(|p| allowed(&s, &p.name))
                    {
                        let n = votes.get(&(g, m.person.clone())).map_or(0, Vec::len);
                        if known.get(&g) == Some(&m.person)
                            && (m.strong
                                || n >= 4 && m.similarity >= 0.38 && m.margin >= 0.08 && x.clear())
                        {
                            l.name = p.name.clone();
                        } else {
                            l.suggestion = p.name.clone()
                        }
                    }
                    if l.name.is_empty()
                        && let Some((name, confident)) =
                            reference_match(&self.bank, &references, &by_entry, x)
                        && known
                            .get(&g)
                            .is_none_or(|id| self.bank.people[id].name == name)
                    {
                        if confident {
                            l.name = name;
                            l.suggestion.clear();
                        } else if l.suggestion.is_empty() {
                            l.suggestion = name;
                        }
                    }
                    if used.insert(i) && x.clear() {
                        if let Some(names) = corrections.get(&i) {
                            if names.len() == 1
                                && referenced.contains(&i)
                                && let Some(k) = person(&self.bank, names.first().unwrap())
                                && self.bank.learning_match(x, Some(&k)).is_some()
                            {
                                owners.insert(x.id, k.clone());
                                evidence.push((x.clone(), Some(k)))
                            }
                        } else if !l.name.is_empty()
                            && m.eligible
                            && self.bank.learning_match(x, None).is_some()
                            && self
                                .bank
                                .people
                                .get(&m.person)
                                .is_some_and(|a| a.name == l.name)
                        {
                            owners.insert(x.id, m.person.clone());
                            evidence.push((x.clone(), None))
                        }
                    }
                }
                labels.insert(e.id, l);
            }
            if self.is_set() {
                return Err(err("已停止识别发言人"));
            }
            let shared = self.owner.upgrade().ok_or_else(|| err("已退出"))?;
            let mut vault = Vault::load(&shared.data)?;
            if vault.rev != self.revision {
                return Err(err("声纹库已更新，本次未保存新声纹。"));
            }
            let learn = meta.status == "ended"
                && vault.enabled
                && !self.bank.people.is_empty()
                && vault.first_source(&meta.id, &self.store)?
                && vault.bank.finish(&meta.id, &meta.started_at, &evidence);
            let progress = learn && vault.bank.people == self.bank.people;
            if learn {
                // Record only samples that survived retention or contributed a support vote.
                let mut votes = BTreeSet::new();
                let claims = by_entry
                    .iter()
                    .filter_map(|(&id, sample)| {
                        let person = owners.get(&sample.id)?;
                        let entries = &vault.bank.people.get(person)?.samples;
                        let voted = entries.iter().any(|entry| {
                            entry.support.contains(&meta.id)
                                && (0.60..0.995).contains(&sample.similarity(&entry.sample))
                        });
                        if voted {
                            votes.insert(id);
                        }
                        let retained = voted
                            || entries.iter().any(|entry| {
                                entry.meeting == meta.id && entry.sample.id == sample.id
                            });
                        retained.then(|| (id, person.clone()))
                    })
                    .collect();
                vault.votes.insert(meta.id.clone(), votes);
                vault.claims.insert(meta.id.clone(), claims);
                if progress {
                    vault.claims.insert(meta.id.clone(), Default::default());
                }
            }
            // Candidate-only groups must not influence the identities allocated to persisted rows.
            let assigned = s.review_groups(&labels, picks.keys().copied())?;
            let candidates: BTreeMap<_, _> = picks
                .into_iter()
                .map(|(id, items)| (assigned[&id], items))
                .collect();
            let reviewed: BTreeMap<_, _> = labels
                .iter()
                .map(|(&id, l)| (id, assigned[&l.group]))
                .collect();
            let index = identity.and_then(|source| {
                restore::index(source, &candidates, &reviewed, &by_entry, entries)
            });
            self.message("正在保存识别结果…");
            self.commit(false, |shared| {
                let updated = self.store.save_review_with(revision, &labels, |db, _| {
                    if let Some(data) = &index {
                        MeetingStore::set_review_index(db, Some(data))?;
                    }
                    if learn {
                        vault.coupled_update(db, &shared.data, false, progress)?;
                    }
                    Ok(())
                })?;
                self.store.retry_export();
                shared.voice_publish(&self.store, updated, true);
                self.update(|job| {
                    // The thread publishes idle after Worker::drop and the analysis
                    // lease are released. Until then a second run must stay blocked.
                    job.picks = candidates;
                    job.clips = clips;
                    job.split = split;
                    job.by_entry = by_entry;
                    job.reviewed = reviewed;
                    job.restored_links.clear();
                    job.status = if pcm.is_some() {
                        job.review_status()
                    } else {
                        format!(
                            "已根据本场声纹识别 {} / {} 段发言，其余保留原有标记。",
                            labels.len(),
                            entries.len()
                        )
                    };
                    if !job.picks.is_empty() && index.is_none() {
                        job.status
                            .push_str(" 如需添加声纹，请在切换会议或退出前保存。");
                    }
                });
                Ok(())
            })?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_mixed_meeting_visits_only_overlapping_rows_and_can_cancel() {
        for n in [1000, 2000, 4000] {
            let entries: Vec<_> = (0..n)
                .map(|i| TranscriptEntry {
                    id: i,
                    source_key: i.to_string(),
                    start_seconds: i as f64,
                    end_seconds: i as f64 + 0.8,
                    text: String::new(),
                })
                .collect();
            let rows: Vec<_> = entries
                .iter()
                .map(|e| Sample {
                    id: e.id,
                    start: e.start_seconds,
                    end: e.end_seconds,
                    vector: vec![],
                    quality: 1.,
                    seconds: 0.8,
                    overlap: false,
                })
                .collect();
            let intervals = Intervals::new(&rows);
            let mixed: Vec<_> = entries
                .iter()
                .flat_map(|e| intervals.intersect(&rows, e))
                .collect();
            assert_eq!(mixed.len(), rows.len());
            let ids = vec![1; rows.len()];
            assert_eq!(
                align(
                    &entries,
                    &rows,
                    &ids,
                    &intervals,
                    false,
                    &mut BTreeSet::new(),
                    || false
                )
                .unwrap()
                .len(),
                rows.len()
            );
            let calls = std::cell::Cell::new(0);
            assert!(
                align(
                    &entries,
                    &rows,
                    &ids,
                    &intervals,
                    false,
                    &mut BTreeSet::new(),
                    || {
                        calls.set(calls.get() + 1);
                        calls.get() > 10
                    }
                )
                .is_err()
            );
            assert_eq!(calls.get(), 11);
        }
    }
}
