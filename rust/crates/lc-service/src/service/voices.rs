mod analysis;
mod api;
pub(super) mod library;
mod restore;
#[cfg(test)]
mod tests;
use super::{vault::Vault, *};
use lc_meetings::store::{
    Speakers, TranscriptEntry, TurnSource, VoiceLabel, validate_participants,
};
use lc_voice::{
    Bank, Pick, Sample, cluster, quality, suggest,
    worker::{Stop, Worker},
};
use std::collections::{BTreeMap, BTreeSet};
type Labels = BTreeMap<i64, VoiceLabel>;
type Input = (TranscriptEntry, Vec<f32>, bool);
fn err(s: &str) -> ServiceError {
    ServiceError::request_failed(s)
}
fn model_error() -> ServiceError {
    err("无法识别发言人，原分组已保留。请检查模型文件和识别组件。")
}
impl Shared {
    /// Keep this lease outside the meeting tree. Windows must be able to remove
    /// the whole directory while the exclusion against a concurrent run is held.
    pub(super) fn analysis_lease(&self, directory: &Path) -> Result<fs::File> {
        let name = directory.file_name().ok_or_else(|| err("会议目录无效"))?;
        let path = self
            .meetings
            .join(format!(".lc-analysis-{}.lock", name.to_string_lossy()));
        lc_meetings::ownership::try_acquire(&path)?
            .ok_or_else(|| err("其他进程正在使用此会议记录，请稍后重试。"))
    }

    fn voice_exe(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(path) = self.hooks.voice_exe.lock().clone() {
            return path;
        }
        std::env::current_exe()
            .unwrap_or_default()
            .with_file_name("voice")
            .join("voice-worker.exe")
    }
}
fn models(root: &Path, full: bool) -> bool {
    [
        ("campplus.onnx", 28281139),
        ("segmentation.onnx", 5992913),
        ("eres2net.onnx", 39593762),
    ]
    .iter()
    .take(if full { 3 } else { 1 })
    .all(|(n, z)| fs::metadata(root.join(n)).is_ok_and(|m| m.is_file() && m.len() == *z))
}
#[derive(Default)]
pub(super) struct Voices {
    generation: u64,
    stop: Stop,
    worker: Option<thread::JoinHandle<()>>,
    directory: Option<PathBuf>,
    skipped: usize,
    meeting: String,
    tx: Option<Sender<Input>>,
    paths: Option<(PathBuf, PathBuf)>,
    by_entry: BTreeMap<i64, Sample>,
    reviewed: BTreeMap<i64, u32>,
    restored_links: BTreeMap<i64, i64>,
    status: String,
    percent: Option<u8>,
    busy: bool,
    picks: BTreeMap<u32, Vec<Pick>>,
    clips: BTreeMap<i64, Vec<i16>>,
    split: bool,
}
impl Voices {
    pub fn cancel(&mut self) {
        self.interrupt();
        self.meeting.clear();
        self.picks.clear();
        self.clips.clear();
        self.split = false;
        self.by_entry.clear();
        self.reviewed.clear();
        self.restored_links.clear();
    }
    fn interrupt(&mut self) {
        self.stop.cancel();
        self.tx = None;
        self.paths = None;
        self.generation += 1;
        self.busy = false;
        self.status.clear();
        self.percent = None;
        self.skipped = 0;
    }
    pub(super) fn live_paths(&self) -> Option<(PathBuf, PathBuf)> {
        self.paths.clone()
    }
    pub fn live(&self) -> bool {
        self.tx.is_some()
    }
    fn review_status(&self) -> String {
        match self.picks.len() {
            0 => "发言人识别完成".to_owned(),
            n => format!("发言人识别完成 · {n} 组声纹待确认"),
        }
    }
    fn status(&self) -> String {
        if self.skipped == 0 {
            self.status.clone()
        } else {
            format!("{} · 实时识别已跳过 {} 段发言", self.status, self.skipped)
        }
    }
    fn event(&self) -> Value {
        json!({"meeting_id":self.meeting,"generation":self.generation,"busy":self.busy,"status":self.status(),"percent":self.percent})
    }
    pub fn active_directory(&self) -> Option<PathBuf> {
        self.directory.clone().filter(|_| self.busy)
    }
}
impl Shared {
    // Commands serialize lifecycle changes. Never join while holding state or voices.
    // Task::commit checks cancellation while waiting for the command lock.
    pub(super) fn stop_voices(&self, clear: bool) {
        self.voice_history.lock().take();
        let handle = {
            let mut job = self.voices.lock();
            if clear {
                job.cancel();
            } else {
                job.interrupt();
            }
            job.directory = None;
            job.worker.take()
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
    pub(super) fn finish_voices(&self, completed: bool) {
        if completed {
            let mut job = self.voices.lock();
            job.tx = None;
            job.paths = None;
        } else {
            self.stop_voices(true);
        }
    }
    pub(super) fn voice_failure(&self, error: ServiceError) {
        let Some(meeting) = self
            .state
            .lock()
            .meeting
            .as_ref()
            .map(|m| m.data.metadata.id.clone())
        else {
            return;
        };
        let event = {
            let mut job = self.voices.lock();
            job.meeting = meeting;
            job.busy = false;
            job.percent = None;
            job.status = error.message;
            job.event()
        };
        self.emit("meeting.voice.status", event);
    }
    pub(super) fn queue_voice(
        &self,
        entry: Option<TranscriptEntry>,
        pcm: Option<Vec<f32>>,
        source: Option<TurnSource>,
    ) {
        let (Some(entry), Some(pcm)) = (entry, pcm) else {
            return;
        };
        let event = {
            let mut job = self.voices.lock();
            let Some(tx) = &job.tx else {
                return;
            };
            if tx
                .try_send((entry, pcm, source == Some(TurnSource::Mixed)))
                .is_ok()
            {
                return;
            }
            job.skipped += 1;
            job.event()
        };
        self.emit("meeting.voice.status", event);
    }
}
struct Task {
    anonymous: bool,
    owner: Weak<Shared>,
    store: Arc<MeetingStore>,
    generation: u64,
    stop: Stop,
    model: PathBuf,
    exe: PathBuf,
    revision: i64,
    bank: Bank,
}
impl Cancellation for Task {
    fn is_set(&self) -> bool {
        self.stop.stopped()
    }
}
fn crop(x: &[f32], a: f64, b: f64) -> &[f32] {
    &x[((a * 16000.).round() as usize).min(x.len())..((b * 16000.).round() as usize).min(x.len())]
}
fn lane(e: &TranscriptEntry) -> Option<usize> {
    if e.source_key.starts_with("live:mic:") {
        Some(0)
    } else if e.source_key.starts_with("live:system:") {
        Some(1)
    } else {
        None
    }
}

#[derive(Debug)]
struct ReviewAudio {
    mic: Vec<f32>,
    system: Option<Vec<f32>>,
}
impl ReviewAudio {
    fn len(&self) -> usize {
        self.mic.len()
    }
    fn channel(&self, i: usize) -> &[f32] {
        if i == 1
            && let Some(x) = &self.system
        {
            x
        } else {
            &self.mic
        }
    }
    fn for_clip(&self, id: i64) -> &[f32] {
        self.channel((id & 1) as usize)
    }
}

trait ReviewProgress: Cancellation {
    fn message(&self, label: &'static str);
    fn stage(&self, label: &'static str) -> impl FnMut(u32, u32) + '_;
}
impl ReviewProgress for Task {
    fn message(&self, label: &'static str) {
        Task::message(self, label)
    }
    fn stage(&self, label: &'static str) -> impl FnMut(u32, u32) + '_ {
        Task::stage(self, label)
    }
}

// The same boundaries, lane IDs and overlap exclusions apply in both entry points.
fn review_samples(
    w: &mut impl Extractor,
    entries: &[TranscriptEntry],
    pcm: &ReviewAudio,
    ended: bool,
    progress: &impl ReviewProgress,
) -> Result<Vec<Sample>> {
    let last = entries.iter().map(|e| e.end_seconds).fold(0., f64::max);
    let mut all = vec![];
    for channel in 0..=usize::from(pcm.system.is_some()) {
        if pcm.system.is_some() && !entries.iter().any(|e| lane(e) == Some(channel)) {
            continue;
        }
        let input = pcm.channel(channel);
        let track = if ended { input } else { crop(input, 0., last) };
        let label = match (pcm.system.is_some(), channel) {
            (true, 0) => "正在分析麦克风录音",
            (true, _) => "正在分析系统声音",
            _ => "正在分析录音",
        };
        progress.message(label);
        let ranges = w
            .segments(track, &mut progress.stage(label))
            .map_err(|_| model_error())?;
        let ranges = respect_cuts(ranges, entries, pcm.system.as_ref().map(|_| channel));
        let overlapping = overlaps(&ranges);
        let mut report = progress.stage("正在提取声纹");
        let total = ranges.len() as u32;
        report(0, total);
        for (i, &(a, b)) in ranges.iter().enumerate() {
            if progress.is_set() {
                return Err(err("已停止识别发言人"));
            }
            let chunk = crop(track, a, b);
            // Stereo clip IDs keep their channel through the recommendation index.
            let id = if pcm.system.is_some() {
                2 * (i as i64 + 1) + channel as i64
            } else {
                i as i64 + 1
            };
            if chunk.len() >= 2800
                && let Some(s) = sample(w, id, a, b, chunk, overlapping[i])?
            {
                all.push(s)
            }
            report(i as u32 + 1, total)
        }
    }
    Ok(all)
}

fn audio(
    store: &MeetingStore,
    stop: &dyn Cancellation,
    entries: &[TranscriptEntry],
) -> Result<Option<(ReviewAudio, Option<(String, i64)>)>> {
    let mut stereo = false;
    let _recording;
    let (file, identity) = if let Some(path) = recording_path(store.directory())? {
        _recording =
            lc_meetings::ownership::try_acquire(&store.directory().join(".lc-recording.lock"))?
                .ok_or_else(|| err("录音仍在写入或使用中，请稍后重试。"))?;
        let mut file = FileInput::open(&path)?;
        let identity = crate::file_input::identity(&file);
        if path.extension().is_some_and(|ext| ext == "opus") {
            file = crate::tracks::decode(&file, stop)?;
        }
        stereo = lc_meetings::recordings::stereo_recording(&mut file)
            .map_err(|_| err("录音读取失败"))?;
        (file, identity)
    } else if let Some(s) = store.voice_file_source()? {
        let (file, original) = FileInput::for_voices(&s, stop)?;
        (file, Some(original))
    } else {
        return Ok(None);
    };
    Ok(Some((read_pcm(file, stereo, stop, entries)?, identity)))
}

fn read_pcm(
    mut file: fs::File,
    stereo: bool,
    stop: &dyn Cancellation,
    entries: &[TranscriptEntry],
) -> Result<ReviewAudio> {
    use std::io::{Read, Seek, SeekFrom};
    let mut pcm = vec![];
    let mut system = None;
    if stereo && entries.iter().all(|e| lane(e).is_some()) {
        let bad = |_| err("录音不完整，已保留原有标记，声纹库未更新。");
        let bytes = file.metadata().map_err(bad)?.len().saturating_sub(44);
        if bytes % 4 != 0 || bytes / 4 > 345_600_000 {
            return Err(err("双路录音超过 6 小时或数据不完整。"));
        }
        let n = (bytes / 4) as usize;
        file.seek(SeekFrom::Start(44)).map_err(bad)?;
        let mut right = Vec::new();
        for channel in [&mut pcm, &mut right] {
            channel
                .try_reserve_exact(n)
                .map_err(|_| err("内存不足，无法分析双路录音。"))?
        }
        let mut buf = vec![0; 64000];
        while pcm.len() < n {
            if stop.is_set() {
                return Err(err("已停止识别发言人"));
            }
            let size = ((n - pcm.len()) * 4).min(buf.len());
            file.read_exact(&mut buf[..size]).map_err(bad)?;
            for b in buf[..size].chunks_exact(4) {
                pcm.push(i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.);
                right.push(i16::from_le_bytes([b[2], b[3]]) as f32 / 32768.);
            }
        }
        system = Some(right);
    } else {
        let decoder = lc_asr_audio_file::AudioDecoder::default();
        for c in decoder.chunks(lc_asr_core::AudioSource::Reader(&mut file), 30.) {
            if stop.is_set() {
                return Err(err("已停止识别发言人"));
            }
            let c = c?;
            if pcm.len() + c.audio.samples().len() > 345_600_000 {
                return Err(err("录音超过 6 小时，无法重新识别发言人。原分组已保留。"));
            }
            pcm.extend_from_slice(c.audio.samples());
        }
    }
    // A correctly finalized WAV may still be only the prefix before a disk failure.
    // Allow timestamp rounding but never replace later labels with "unidentified".
    let end = pcm.len() as f64 / 16000.;
    if entries.iter().any(|e| e.end_seconds > end + 0.020) {
        return Err(err("录音不完整，已保留原有标记，声纹库未更新。"));
    }
    Ok(ReviewAudio { mic: pcm, system })
}

// Preserve the user's boundaries even when the acoustic model emits
// one interval spanning two speakers. Keep independent audio lanes separate.
fn respect_cuts(
    mut ranges: Vec<(f64, f64)>,
    entries: &[TranscriptEntry],
    lane_id: Option<usize>,
) -> Vec<(f64, f64)> {
    let mut cuts: Vec<_> = entries
        .iter()
        .filter(|e| e.source_key.contains(":cut:") && (lane_id.is_none() || lane(e) == lane_id))
        .map(|e| e.start_seconds)
        .collect();
    if cuts.is_empty() {
        return ranges;
    }
    cuts.sort_by(f64::total_cmp);
    let mut parts = Vec::with_capacity(ranges.len() + cuts.len());
    for (mut a, b) in ranges.drain(..) {
        for &t in &cuts[cuts.partition_point(|&t| t <= a)..] {
            if t >= b {
                break;
            }
            if t > a {
                parts.push((a, t));
                a = t;
            }
        }
        parts.push((a, b));
    }
    parts.sort_by(|a, b| a.0.total_cmp(&b.0));
    parts
}
fn overlaps(ranges: &[(f64, f64)]) -> Vec<bool> {
    let mut furthest = 0_f64;
    ranges
        .iter()
        .enumerate()
        .map(|(i, &(start, end))| {
            let overlap = furthest - start > 0.08
                || ranges
                    .get(i + 1)
                    .is_some_and(|&(next, _)| end - next > 0.08);
            furthest = furthest.max(end);
            overlap
        })
        .collect()
}
trait Extractor {
    fn vector_for_clip(&mut self, pcm: &[f32]) -> std::io::Result<Option<Vec<f32>>>;
    fn segments(
        &mut self,
        pcm: &[f32],
        progress: &mut dyn FnMut(u32, u32),
    ) -> std::io::Result<Vec<(f64, f64)>>;
}
impl Extractor for Worker {
    fn vector_for_clip(&mut self, pcm: &[f32]) -> std::io::Result<Option<Vec<f32>>> {
        self.try_vector(pcm)
    }
    fn segments(
        &mut self,
        pcm: &[f32],
        progress: &mut dyn FnMut(u32, u32),
    ) -> std::io::Result<Vec<(f64, f64)>> {
        self.segments_with_progress(pcm, progress)
    }
}
fn sample(
    w: &mut impl Extractor,
    id: i64,
    start: f64,
    end: f64,
    x: &[f32],
    overlap: bool,
) -> Result<Option<Sample>> {
    let (seconds, quality) = quality(x);
    if seconds == 0. {
        return Ok(None);
    }
    let Some(vector) = w.vector_for_clip(x).map_err(|_| model_error())? else {
        return Ok(None);
    };
    Ok(Some(Sample {
        id,
        start,
        end,
        seconds,
        quality,
        vector,
        overlap,
    }))
}
fn manual(s: &Speakers, id: i64) -> Option<&str> {
    if let Some(r) = s.labels.get(&id).filter(|r| r.manual) {
        return Some(&r.name);
    }
    if s.settings.review_links.contains_key(&id) {
        return Some("");
    }
    if let Some(g) = s.settings.overrides.get(&id) {
        return Some(s.settings.bindings.get(g).map_or("", String::as_str));
    }
    s.settings
        .bindings
        .get(s.turns.get(&id)?)
        .map(String::as_str)
}
fn allowed(s: &Speakers, name: &str) -> bool {
    s.settings.participants.is_empty() || s.settings.participants.iter().any(|x| x == name)
}
fn person(b: &Bank, name: &str) -> Option<String> {
    b.people
        .iter()
        .find(|(_, p)| p.name == name)
        .map(|(id, _)| id.clone())
}
fn reference_index(s: &Speakers) -> BTreeMap<i64, String> {
    s.labels
        .iter()
        .filter(|(_, l)| l.reference && !l.name.is_empty() && allowed(s, &l.name))
        .map(|(&id, l)| (id, l.name.clone()))
        .collect()
}
// A single best match over many corrections is prone to false positives.
// A weak match can be offered for confirmation, but never assigns a name.
fn reference_match(
    bank: &Bank,
    references: &BTreeMap<i64, String>,
    samples: &BTreeMap<i64, Sample>,
    x: &Sample,
) -> Option<(String, bool)> {
    if !x.clear() {
        return None;
    }
    let mut ranked = BTreeMap::<String, f32>::new();
    for (&id, name) in references {
        if let Some(r) = samples.get(&id).filter(|r| r.clear() && r.id != x.id) {
            let t = ranked.entry(name.clone()).or_default();
            *t = t.max(x.similarity(r));
        }
    }
    let mut order: Vec<_> = ranked.into_iter().collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (name, top) = order.first()?;
    if *top < 0.60 || *top - order.get(1).map_or(0., |p| p.1) < 0.10 {
        return None;
    }
    let matched = bank.identify(x);
    if matched.strong
        && bank
            .people
            .get(&matched.person)
            .is_some_and(|p| p.name != *name)
    {
        return None;
    }
    let competitor = bank
        .people
        .values()
        .filter(|p| p.name != *name)
        .flat_map(|p| &p.samples)
        .filter(|e| e.trusted())
        .map(|e| x.similarity(&e.sample))
        .fold(0., f32::max);
    if *top - competitor < 0.10 {
        return None;
    }
    let mut support = BTreeSet::new();
    for (&id, candidate) in references {
        if candidate == name
            && let Some(r) = samples.get(&id)
            && r.id != x.id
            && r.clear()
            && x.similarity(r) >= 0.72
        {
            support.insert(r.id);
            if support.len() == 2 {
                break;
            }
        }
    }
    Some((
        name.clone(),
        *top >= 0.85 || *top >= 0.78 && support.len() >= 2,
    ))
}

#[derive(Default)]
struct LiveEvidence {
    revision: Option<u64>,
    references: BTreeMap<i64, String>,
    matches: BTreeMap<i64, String>,
    by_name: BTreeMap<String, Vec<i64>>,
}
impl LiveEvidence {
    fn refresh(&mut self, s: &Speakers) {
        if self.revision == Some(s.settings.revision) {
            return;
        }
        self.revision = Some(s.settings.revision);
        self.references = reference_index(s);
        self.by_name.clear();
        for (&id, name) in &self.matches {
            if manual(s, id).is_none() && !name.is_empty() && allowed(s, name) {
                self.by_name.entry(name.to_owned()).or_default().push(id);
            }
        }
    }
    fn observe(&mut self, id: i64, matched: String, corrected: Option<String>) {
        if corrected.is_none() && !matched.is_empty() {
            self.by_name.entry(matched.clone()).or_default().push(id);
        }
        self.matches.insert(id, matched);
    }
}
fn live_label(
    bank: &Bank,
    index: &LiveEvidence,
    samples: &BTreeMap<i64, Sample>,
    x: &Sample,
    group: u32,
    matched: Option<&str>,
    strong: bool,
) -> VoiceLabel {
    let mut label = VoiceLabel {
        group,
        ..Default::default()
    };
    if x.overlap {
        return label;
    }
    if let Some((name, confident)) = reference_match(bank, &index.references, samples, x) {
        if confident {
            label.name = name;
            return label;
        }
        if matched.is_none() {
            label.suggestion = name;
            return label;
        }
    }
    if let Some(name) = matched {
        let confirmed = strong
            && index
                .by_name
                .get(name)
                .into_iter()
                .flatten()
                .rev()
                .filter_map(|id| samples.get(id))
                .any(|v| {
                    v.id != x.id
                        && v.clear()
                        && v.end <= x.start
                        && (0.50..0.995).contains(&v.similarity(x))
                });
        if confirmed {
            label.name = name.to_owned();
        } else {
            label.suggestion = name.to_owned();
        }
    }
    label
}
fn as_pcm(x: &[f32]) -> Vec<i16> {
    x.iter().map(|v| (*v * 32768.) as i16).collect()
}
impl Task {
    fn update(&self, f: impl FnOnce(&mut Voices)) {
        if let Some(shared) = self.owner.upgrade() {
            let mut job = shared.voices.lock();
            if job.generation != self.generation {
                return;
            }
            f(&mut job);
            let event = job.event();
            drop(job);
            shared.emit("meeting.voice.status", event);
        }
    }
    fn message(&self, msg: &str) {
        self.update(|job| {
            job.status = msg.into();
            job.percent = None;
        })
    }
    // Each stage has its own unit of work. No estimate of overall time.
    fn stage(&self, label: &'static str) -> impl FnMut(u32, u32) + '_ {
        let mut last = None;
        move |current, total| {
            if total == 0 || current > total {
                return;
            }
            let now = std::time::Instant::now();
            if current < total && last.is_some_and(|t| now.duration_since(t).as_millis() < 150) {
                return;
            }
            last = Some(now);
            self.update(|job| {
                job.status = format!("{label} · {current}/{total}");
                job.percent = Some((100 * current as u64 / total as u64) as u8);
            });
        }
    }
    fn commit(&self, live: bool, run: impl FnOnce(&Arc<Shared>) -> Result<()>) -> Result<()> {
        let shared = self.owner.upgrade().ok_or_else(|| err("已退出"))?;
        let _lock = loop {
            if self.is_set() {
                return Err(err("已停止识别发言人"));
            }
            if let Some(lock) = shared.commands.try_lock_for(Duration::from_millis(10)) {
                break lock;
            }
        };
        if self.is_set()
            || shared.voices.lock().generation != self.generation
            || !shared
                .current_store()
                .is_some_and(|s| Arc::ptr_eq(&s, &self.store))
        {
            return Err(err("该会议已切换"));
        }
        if !live && shared.state.lock().session.is_some() {
            return Err(err("请等待转写结束"));
        }
        if Vault::revision(&shared.data)? != self.revision {
            return Err(err("声纹库已更新，请重新识别发言人。"));
        }
        run(&shared)
    }
    fn run(&self, rx: crossbeam_channel::Receiver<Input>) -> Result<()> {
        let mut w =
            Worker::open(&self.exe, &self.model, self.stop.clone()).map_err(|_| model_error())?;
        self.run_with(rx, &mut w)
    }
    fn run_with(
        &self,
        rx: crossbeam_channel::Receiver<Input>,
        w: &mut impl Extractor,
    ) -> Result<()> {
        let mut samples = BTreeMap::new();
        let mut index = LiveEvidence::default();
        for (e, pcm, mixed) in rx {
            if self.is_set() {
                return Ok(());
            }
            if mixed || pcm.len() < 8000 || quality(&pcm).0 < 0.45 {
                continue;
            }
            let Some(x) = sample(w, e.id, e.start_seconds, e.end_seconds, &pcm, false)? else {
                continue;
            };
            self.publish_live(&x, &mut index, &samples)?;
            samples.insert(e.id, x);
        }
        self.review(w, samples)
    }
    fn publish_live(
        &self,
        x: &Sample,
        index: &mut LiveEvidence,
        samples: &BTreeMap<i64, Sample>,
    ) -> Result<()> {
        let matched = self.bank.identify(x);
        let person = self.bank.people.get(&matched.person);
        self.commit(true, |shared| {
            for attempt in 0..2 {
                let (revision, group, corrected, permitted) = {
                    let state = shared.state.lock();
                    let s = state
                        .meeting
                        .as_ref()
                        .filter(|m| Arc::ptr_eq(&m.store, &self.store))
                        .and_then(|m| m.data.speakers.as_ref())
                        .ok_or_else(|| err("会议已切换"))?;
                    index.refresh(s);
                    (
                        s.settings.revision,
                        *s.turns
                            .get(&x.id)
                            .ok_or_else(|| err("本段发言尚未完成转写。"))?,
                        manual(s, x.id).map(str::to_owned),
                        person
                            .filter(|p| allowed(s, &p.name))
                            .map(|p| p.name.as_str()),
                    )
                };
                let label = live_label(
                    &self.bank,
                    index,
                    samples,
                    x,
                    group,
                    permitted,
                    matched.strong,
                );
                let write =
                    corrected.is_none() && !(label.name.is_empty() && label.suggestion.is_empty());
                if write && !self.store.save_live_label(revision, x.id, &label)? {
                    // A different instance can edit this meeting without taking our command lock.
                    let latest = self.store.speakers()?.ok_or_else(|| err("会议已切换"))?;
                    shared.voice_publish(&self.store, latest, false);
                    if attempt == 0 {
                        continue;
                    }
                    return Err(err(
                        "发言人信息正在更新，已保留手动修改的姓名。请稍后重试。",
                    ));
                }
                index.observe(
                    x.id,
                    person
                        .filter(|_| matched.strong)
                        .map(|p| p.name.clone())
                        .unwrap_or_default(),
                    corrected,
                );
                if !write {
                    return Ok(());
                }
                let mut state = shared.state.lock();
                if let Some(m) = state.meeting.as_mut()
                    && let Some(s) = m.data.speakers.as_mut()
                {
                    s.labels.insert(x.id, label.clone());
                    let id = m.data.metadata.id.clone();
                    let delta = json!({
                        "meeting_id":id,"entry_id":x.id,"revision":revision,"label":label
                    });
                    shared.emit_locked(&mut state, "meeting.voice", delta);
                }
                let ended = state.session.is_none();
                drop(state);
                if ended {
                    self.store.retry_export();
                    shared.publish_export(self.store.directory(), self.store.export_error(), true)
                }
                break;
            }
            Ok(())
        })
    }
    fn review(&self, w: &mut impl Extractor, samples: BTreeMap<i64, Sample>) -> Result<()> {
        if self.is_set() {
            return Ok(());
        }
        self.message("正在读取录音和转写记录…");
        let entries = self.store.entries(0, None)?;
        if entries.is_empty() {
            return Err(err("还没有可识别的发言。"));
        }
        let full = models(&self.model, true);
        let pcm = if full {
            audio(&self.store, self, &entries)?
        } else {
            None
        };
        if let Some((pcm, identity)) = pcm.as_ref() {
            let ended = self.store.metadata()?.status == "ended";
            let all = review_samples(w, &entries, pcm, ended, self)?;
            self.analyze(w, &entries, all, Some(pcm), identity.as_ref())?
        } else {
            if samples.is_empty() {
                return Err(err("没有可用的录音或声纹，无法识别发言人。"));
            }
            self.analyze(w, &entries, samples.into_values().collect(), None, None)?
        }
        Ok(())
    }
}
