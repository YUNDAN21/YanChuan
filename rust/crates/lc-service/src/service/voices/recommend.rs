//! Read-only recommendations for the standalone library. The worker owns a
//! detached snapshot. It never opens a writable meeting or holds a service lock.
use super::*;

#[derive(PartialEq)]
pub(super) struct Snapshot {
    pub(super) entries: Vec<TranscriptEntry>,
    pub(super) speakers: Speakers,
    ended: bool,
    index: Option<String>,
}

impl Snapshot {
    pub(super) fn load(item: &MeetingListItem) -> Result<Self> {
        let (meta, entries, speakers, index) = MeetingStore::recorded_voice_data(&item.directory)?;
        if meta.id != item.id || meta.file_progress.is_some() {
            return Err(stale());
        }
        Ok(Self {
            entries,
            speakers: speakers.unwrap_or_default(),
            ended: meta.status == "ended",
            index,
        })
    }
}

// A bounded, session-only cache of clip times and scores, never audio, names
// or embeddings. The saved post-meeting index also works after a restart.
pub(in super::super::super) struct Cached {
    stamp: (String, i64),
    revision: u64,
    raw: String,
}

struct Progress {
    stop: Stop,
    value: Arc<Mutex<Value>>,
}
impl Cancellation for Progress {
    fn is_set(&self) -> bool {
        self.stop.stopped()
    }
}
impl ReviewProgress for Progress {
    fn message(&self, label: &'static str) {
        *self.value.lock() = json!({"state":"running","label":label});
    }
    fn stage(&self, label: &'static str) -> impl FnMut(u32, u32) + '_ {
        self.message(label);
        move |current, total| {
            if total > 0 && current <= total {
                *self.value.lock() = json!({"state":"running","label":label,
                    "current":current,"total":total,"percent":100.*current as f64/total as f64});
            }
        }
    }
}

#[derive(Serialize)]
struct Group {
    group: u32,
    name: String,
    existing: Option<String>,
    clips: Vec<Excerpt>,
}

struct Report {
    groups: Vec<Group>,
    playback: crate::tracks::Playback,
    reused: bool,
    index: Option<String>,
}

pub(super) struct Search {
    progress: Progress,
    join: Option<JoinHandle<Result<Report>>>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.progress.stop.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Search {
    pub(super) fn start(sh: &Shared, vault: &Vault, h: &History, refresh: bool) -> Result<Self> {
        let folder = sh.model_path(vault);
        let exe = sh.voice_exe();
        if !models(&folder, true) || !exe.is_file() {
            return Err(err("自动分析需要完整的声纹识别模型。"));
        }
        let bank = vault.bank.clone();
        let data = Arc::clone(&h.data);
        let item = h.item.clone();
        let stamp = h.stamp.clone();
        let first = h.clips.len();
        let index = if refresh {
            None
        } else {
            sh.voice_indices
                .lock()
                .get(&item.id)
                .filter(|v| v.stamp == stamp && v.revision == data.speakers.settings.revision)
                .map(|v| v.raw.clone())
                .or_else(|| data.index.clone())
        };
        let progress = Progress {
            stop: Stop::default(),
            value: Default::default(),
        };
        progress.message("正在读取会议录音");
        let job = Progress {
            stop: progress.stop.clone(),
            value: Arc::clone(&progress.value),
        };
        let join = thread::Builder::new()
            .name("voice-history".into())
            .spawn(move || {
                let (mut file, actual, opus) = original(&item)?;
                if actual != stamp {
                    return Err(stale());
                }
                let mut playback = crate::tracks::Playback::default();
                if opus {
                    file = playback.open_with(&file, &job)?;
                }
                let stereo =
                    lc_meetings::recordings::stereo_recording(&mut file).map_err(|_| stale())?;
                let pcm = read_pcm(file, stereo, &job, &data.entries)?;
                job.message("正在加载声纹识别模型");
                let mut worker =
                    Worker::open(&exe, &folder, job.stop.clone()).map_err(|_| model_error())?;
                let (mut groups, reused, index) =
                    analyze(&mut worker, &job, &data, &pcm, &stamp, index, &bank)?;
                let mut id = first;
                for clip in groups.iter_mut().flat_map(|g| &mut g.clips) {
                    clip.id = id;
                    id += 1;
                }
                Ok(Report {
                    groups,
                    playback,
                    reused,
                    index,
                })
            })
            .map_err(|_| err("无法启动录音分析。"))?;
        Ok(Self {
            progress,
            join: Some(join),
        })
    }
}

impl Shared {
    pub(in super::super) fn recommendations(&self, token: &str, cancel: bool) -> Result<Value> {
        let mut active = self.voice_history.lock();
        let h = active
            .as_mut()
            .filter(|h| h.token == token)
            .ok_or_else(stale)?;
        if cancel {
            h.search.take();
            return Ok(json!({"state":"cancelled"}));
        }
        if let Some(result) = &h.result {
            return Ok(result.clone());
        }
        let task = h.search.as_mut().ok_or_else(stale)?;
        if task.join.as_ref().is_some_and(|j| !j.is_finished()) {
            return Ok(task.progress.value.lock().clone());
        }
        let handle = task.join.take().ok_or_else(stale)?;
        h.search.take();
        let report = handle.join().map_err(|_| err("录音分析中断，请重试。"))??;
        if original(&h.item)?.1 != h.stamp || Snapshot::load(&h.item)? != *h.data {
            return Err(stale());
        }
        let result = json!({"state":"ready","groups":report.groups,"reused":report.reused});
        if !report.reused {
            self.voice_indices.lock().remove(&h.item.id);
        }
        if let Some(raw) = report.index {
            let mut cache = self.voice_indices.lock();
            if cache.len() >= 8 {
                cache.pop_first();
            }
            cache.insert(
                h.item.id.clone(),
                Cached {
                    stamp: h.stamp.clone(),
                    revision: h.data.speakers.settings.revision,
                    raw,
                },
            );
        }
        h.playback = report.playback;
        h.clips
            .extend(report.groups.into_iter().flat_map(|group| group.clips));
        h.result = Some(result.clone());
        Ok(result)
    }
}

fn analyze(
    worker: &mut impl Extractor,
    job: &impl ReviewProgress,
    data: &Snapshot,
    pcm: &ReviewAudio,
    stamp: &(String, i64),
    index: Option<String>,
    bank: &Bank,
) -> Result<(Vec<Group>, bool, Option<String>)> {
    let entries = &data.entries;
    if let Some(raw) = index
        && let Ok(saved) = restore::rebuild(&raw, entries, stamp, pcm, worker, job)
    {
        let groups = groups(data, pcm, &saved.picks, &saved.links, bank);
        if !groups.is_empty() {
            return Ok((groups, true, None));
        }
    }
    if job.is_set() {
        return Err(stale());
    }
    let rows = review_samples(worker, entries, pcm, data.ended, job)?;
    job.message("正在区分发言人");
    let ids = analysis::group_rows(entries, &rows, Some(pcm), job)?;
    let mixed = analysis::Intervals::new(&rows).mixed(entries, &rows, &data.speakers, job)?;
    job.message("正在挑选清晰的发言片段");
    let crops = analysis::candidates(worker, &rows, &ids, Some(pcm), &mixed, job)?;
    let picks = lc_voice::suggest_for_library(&crops);
    let groups = groups(data, pcm, &picks, &BTreeMap::new(), bank);
    let index = restore::index(stamp, &picks, &BTreeMap::new(), &BTreeMap::new(), entries);
    Ok((groups, false, index))
}

fn groups(
    data: &Snapshot,
    pcm: &ReviewAudio,
    picks: &BTreeMap<u32, Vec<Pick>>,
    links: &BTreeMap<i64, i64>,
    bank: &Bank,
) -> Vec<Group> {
    let mut result = vec![];
    for (&group, items) in picks {
        let mut clips = vec![];
        let mut names = BTreeSet::new();
        let mut accepted = vec![];
        for pick in items {
            let sample = &pick.clip;
            if !sample.clear() || sample.seconds < 2. || sample.quality < 0.65 {
                continue;
            }
            let channel = (sample.id & 1) as usize;
            let track = match (&pcm.system, channel) {
                (Some(_), 0) => "microphone",
                (Some(_), _) => "system",
                _ => "mix",
            };
            let mut best = 0.;
            let mut entry = None;
            let mut assigned = BTreeSet::new();
            let mut mixed = false;
            for e in &data.entries {
                if pcm.system.is_some() && lane(e) != Some(channel) {
                    continue;
                }
                let overlap = sample.end.min(e.end_seconds) - sample.start.max(e.start_seconds);
                if overlap <= 0. && links.get(&e.id) != Some(&sample.id) {
                    continue;
                }
                if data.speakers.sources.get(&e.id) == Some(&TurnSource::Mixed) {
                    mixed = true;
                    break;
                }
                let (_, name) = speaker_info(&data.speakers, e.id);
                if !name.is_empty() {
                    assigned.insert(name);
                }
                if overlap > best {
                    best = overlap;
                    entry = Some(e);
                }
            }
            if mixed || assigned.len() > 1 {
                continue;
            }
            let assigned = assigned.pop_first().unwrap_or_default();
            if !assigned.is_empty() {
                names.insert(assigned.clone());
            }
            let start = (sample.start * RATE as f64).round() as usize;
            let length = crop(pcm.for_clip(sample.id), sample.start, sample.end).len();
            if !(2 * RATE..=MAX_FRAMES).contains(&length) {
                continue;
            }
            clips.push(Excerpt {
                id: 0,
                entry: entry.map_or(0, |e| e.id),
                start,
                length,
                track,
                speaker: String::new(),
                assigned,
                text: entry
                    .map(|e| e.text.chars().take(140).collect())
                    .unwrap_or_default(),
                score: Some(pick.score),
            });
            accepted.push(pick.clone());
        }
        // Never combine conflicting manual identities into one new voice.
        if clips.len() < 2 || names.len() > 1 {
            continue;
        }
        let name = names.pop_first().unwrap_or_default();
        let existing = bank.enrollment_conflict(&accepted).map(str::to_owned);
        result.push(Group {
            group,
            name,
            existing,
            clips,
        });
    }
    result.sort_by_key(|g| g.existing.is_some());
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Clips {
        segmented: usize,
        turn: usize,
    }
    impl Extractor for Clips {
        fn segments(
            &mut self,
            _: &[f32],
            progress: &mut dyn FnMut(u32, u32),
        ) -> std::io::Result<Vec<(f64, f64)>> {
            self.segmented += 1;
            progress(1, 1);
            Ok(vec![(0., 4.), (4., 8.), (8., 12.)])
        }
        fn vector_for_clip(&mut self, _: &[f32]) -> std::io::Result<Option<Vec<f32>>> {
            let a = (self.turn % 3) as f32 * 0.2;
            self.turn += 1;
            let mut vector = vec![0.; 192];
            vector[0] = a.cos();
            vector[1] = a.sin();
            Ok(Some(vector))
        }
    }
    fn snapshot() -> Snapshot {
        Snapshot {
            ended: true,
            index: None,
            speakers: Speakers::default(),
            entries: (0..3)
                .map(|i| TranscriptEntry {
                    id: i + 1,
                    source_key: format!("live:system:{i}"),
                    start_seconds: i as f64 * 4.,
                    end_seconds: (i + 1) as f64 * 4.,
                    text: format!("发言 {i}"),
                })
                .collect(),
        }
    }
    #[test]
    fn separate_tracks_restore_and_avoid_duplicate_enrollment() {
        let job = Progress {
            stop: Stop::default(),
            value: Default::default(),
        };
        let mut worker = Clips {
            segmented: 0,
            turn: 0,
        };
        let mut data = snapshot();
        let audio = ReviewAudio {
            mic: vec![0.; RATE * 12],
            system: Some(
                (0..RATE * 12)
                    .map(|i| {
                        let gain = if ((i / 320) % 10) < 2 { 0.01 } else { 0.4 };
                        gain * (i as f32 * 0.1).sin()
                    })
                    .collect(),
            ),
        };
        let mut bank = Bank::default();
        let source = ("test".to_owned(), 42);
        let (new, reused, index) =
            analyze(&mut worker, &job, &data, &audio, &source, None, &bank).unwrap();
        assert!(!reused);
        assert_eq!(worker.segmented, 1);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].clips.len(), 3);
        assert!(
            new[0]
                .clips
                .iter()
                .all(|c| c.track == "system" && c.score.is_some())
        );
        let raw = index.unwrap();
        let saved =
            restore::rebuild(&raw, &data.entries, &source, &audio, &mut worker, &job).unwrap();
        let samples: Vec<_> = saved
            .picks
            .values()
            .flatten()
            .map(|p| p.clip.clone())
            .collect();
        bank.enroll_selected("key".into(), "林然".into(), "test", &samples)
            .unwrap();
        let (seen, reused, _) = analyze(
            &mut worker,
            &job,
            &data,
            &audio,
            &source,
            Some(raw.clone()),
            &bank,
        )
        .unwrap();
        assert!(reused);
        assert_eq!(worker.segmented, 1);
        assert_eq!(seen[0].existing.as_deref(), Some("林然"));
        for (id, name) in [(1, "甲"), (2, "乙")] {
            data.speakers.labels.insert(
                id,
                VoiceLabel {
                    manual: true,
                    name: name.into(),
                    ..Default::default()
                },
            );
        }
        assert!(groups(&data, &audio, &saved.picks, &saved.links, &bank).is_empty());
        data.speakers.labels.clear();
        let (_, reused, _) = analyze(
            &mut worker,
            &job,
            &data,
            &audio,
            &("changed".into(), 44),
            Some(raw),
            &bank,
        )
        .unwrap();
        assert!(!reused);
        assert_eq!(worker.segmented, 2);
        job.stop.cancel();
        assert!(analyze(&mut worker, &job, &data, &audio, &source, None, &bank).is_err());
    }
}
