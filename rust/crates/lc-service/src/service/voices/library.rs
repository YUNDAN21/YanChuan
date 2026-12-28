//! Explicit enrollment never changes the source meeting.
#[path = "recommend.rs"]
mod recommend;
use super::*;
pub(in super::super) use recommend::Cached;
use recommend::{Search, Snapshot};
#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;
use std::io::{Read, Seek, SeekFrom};

const RATE: usize = 16_000;
const MAX_FRAMES: usize = RATE * 5;

fn stale() -> ServiceError {
    err("录音或发言内容已变化，请重新选择会议和片段。")
}
fn invalid() -> ServiceError {
    err("请选择同一人的 2～3 段不同发言。")
}

#[derive(Serialize, PartialEq)]
struct Excerpt {
    id: usize,
    entry: i64,
    start: usize,
    length: usize,
    track: &'static str,
    speaker: String,
    assigned: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f32>,
}

fn speaker_info(s: &Speakers, id: i64) -> (String, String) {
    let mut assigned = String::new();
    let key = s.identity(id).unwrap_or_default();
    let alias = s.settings.display_names.get(&key);
    let name = alias
        .cloned()
        .or_else(|| key.strip_prefix("name:").map(str::to_owned))
        .or_else(|| manual(s, id).filter(|n| !n.is_empty()).map(str::to_owned));
    if alias.is_some() || manual(s, id).is_some() {
        assigned = name.clone().unwrap_or_default();
    }
    let speaker = name.unwrap_or_else(|| match s.effective_group(id) {
        None | Some((_, 0)) => "未区分".to_owned(),
        Some((false, g @ 33..=64)) => format!("手动分组 {}", g - 32),
        Some((_, g)) => format!("发言人 {g}"),
    });
    (speaker, assigned)
}

fn excerpts(data: &Snapshot) -> Vec<Excerpt> {
    let mut result = vec![];
    for entry in &data.entries {
        let mut start = (entry.start_seconds * RATE as f64).round() as usize;
        let end = (entry.end_seconds * RATE as f64).round() as usize;
        if end > 6 * 3600 * RATE || end.saturating_sub(start) < 2 * RATE {
            continue;
        }
        let audio_source = data.speakers.sources.get(&entry.id);
        let track = match audio_source {
            Some(TurnSource::Mixed) => continue,
            Some(TurnSource::System) => "system",
            Some(TurnSource::Microphone) => "microphone",
            None => match lane(entry) {
                Some(0) => "microphone",
                Some(1) => "system",
                _ => "mix",
            },
        };
        let (speaker, assigned) = speaker_info(&data.speakers, entry.id);
        let parts = (end - start).div_ceil(MAX_FRAMES);
        let text: String = entry.text.chars().take(140).collect();
        for left in (1..=parts).rev() {
            let length = (end - start) / left;
            result.push(Excerpt {
                id: result.len(),
                entry: entry.id,
                start,
                length,
                track,
                speaker: speaker.clone(),
                assigned: assigned.clone(),
                score: None,
                // The transcript has turn-level timestamps, so present the parent
                // utterance as context rather than guessing word boundaries.
                text: if parts == 1 {
                    text.clone()
                } else {
                    format!("第 {}/{} 段 · {text}", parts + 1 - left, parts)
                },
            });
            start += length;
        }
    }
    result
}

// The UI gets a selection token and excerpt metadata, never the file path. One decoded Opus file can
// be reused across previews, and is released on dismissal or source change.
pub(in super::super) struct History {
    token: String,
    item: MeetingListItem,
    stamp: (String, i64),
    clips: Vec<Excerpt>,
    data: Arc<Snapshot>,
    search: Option<Search>,
    result: Option<Value>,
    playback: crate::tracks::Playback,
}

fn original(item: &MeetingListItem) -> Result<(fs::File, (String, i64), bool)> {
    let path = recording_path(&item.directory)?.ok_or_else(stale)?;
    let file = FileInput::open(&path)?;
    let stamp = crate::file_input::identity(&file).ok_or_else(stale)?;
    Ok((file, stamp, path.extension().is_some_and(|e| e == "opus")))
}

struct InputClip {
    start: usize,
    pcm: Vec<i16>,
}

impl History {
    fn read(&mut self, ids: &[usize], name: Option<&str>) -> Result<Vec<InputClip>> {
        if ids.iter().any(|id| *id >= self.clips.len()) {
            return Err(stale());
        }
        let (mut file, stamp, opus) = original(&self.item)?;
        if self.stamp != stamp {
            return Err(stale());
        }
        if name.is_some() && Snapshot::load(&self.item)? != *self.data {
            return Err(stale());
        }
        if opus {
            file = self.playback.open(&file)?;
        }
        let stereo = lc_meetings::recordings::stereo_recording(&mut file).map_err(|_| stale())?;
        if !stereo {
            let mut header = [0; 44];
            file.read_exact(&mut header).map_err(|_| stale())?;
            let expected = lc_meetings::recordings::wav_header(0, 1).map_err(|_| stale())?;
            if header[..4] != expected[..4] || header[8..40] != expected[8..40] {
                return Err(err("录音格式不支持直接选段，请改用「导入录音」。"));
            }
        }
        let mut result = Vec::new();
        for &id in ids {
            let clip = self.clips.get(id).ok_or_else(stale)?;
            if let Some(name) = name
                && !clip.assigned.is_empty()
                && name != clip.assigned
            {
                return Err(err("所选发言已指定其他姓名，请核对姓名或更换片段。"));
            }
            let offset = 44 + (clip.start * 2) as u64;
            let len = clip.length * 2;
            let bytes = if stereo {
                crate::tracks::range(&mut file, clip.track, offset, len as u64)
                    .map_err(|_| stale())?
                    .1
            } else {
                let mut bytes = vec![0; len];
                file.seek(SeekFrom::Start(offset))
                    .and_then(|_| file.read_exact(&mut bytes))
                    .map_err(|_| stale())?;
                bytes
            };
            if bytes.len() != len {
                return Err(stale());
            }
            result.push(InputClip {
                start: clip.start,
                pcm: bytes
                    .chunks_exact(2)
                    .map(|p| i16::from_le_bytes([p[0], p[1]]))
                    .collect(),
            });
        }
        Ok(result)
    }
}

fn inline_clips(raw: &Value) -> Result<Vec<InputClip>> {
    let clips = raw
        .as_array()
        .filter(|v| (2..=3).contains(&v.len()))
        .ok_or_else(invalid)?;
    clips
        .iter()
        .map(|clip| {
            let start = clip["start"]
                .as_u64()
                .filter(|&i| i <= (6 * 3600 * RATE) as u64)
                .ok_or_else(invalid)? as usize;
            let values = clip["pcm"]
                .as_array()
                .filter(|v| (RATE * 2..=MAX_FRAMES).contains(&v.len()))
                .ok_or_else(invalid)?;
            let pcm = values
                .iter()
                .map(|x| {
                    x.as_i64()
                        .and_then(|n| i16::try_from(n).ok())
                        .ok_or_else(invalid)
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(InputClip { start, pcm })
        })
        .collect()
}

fn extract(clips: Vec<InputClip>, worker: &mut impl Extractor) -> Result<Vec<Sample>> {
    let mut result = Vec::new();
    for (i, clip) in clips.into_iter().enumerate() {
        let pcm: Vec<_> = clip.pcm.iter().map(|&x| x as f32 / 32768.).collect();
        let start = clip.start as f64 / RATE as f64;
        let end = (clip.start + pcm.len()) as f64 / RATE as f64;
        let (seconds, q) = quality(&pcm);
        if seconds < 2. || q < 0.65 {
            return Err(err(&format!(
                "{} 的人声太短或不够清晰，请换一段发言。",
                lc_meetings::store::timestamp(start)
            )));
        }
        let vector = worker
            .vector_for_clip(&pcm)
            .map_err(|_| err("无法读取声纹识别模型，请检查模型文件。"))?
            .ok_or_else(|| err("未能提取声纹，请选择清晰的单人发言。"))?;
        result.push(Sample {
            id: i as i64 + 1,
            start,
            end,
            seconds,
            quality: q,
            vector,
            overlap: false,
        });
    }
    Ok(result)
}

impl Shared {
    pub(super) fn release_history(&self, token: &str) {
        let mut cache = self.voice_history.lock();
        if cache.as_ref().is_some_and(|h| h.token == token) {
            *cache = None;
        }
    }

    pub(super) fn library_action(
        &self,
        method: &str,
        p: &Map<String, Value>,
        v: &mut Vault,
    ) -> Result<Value> {
        let token = p.get("token").and_then(Value::as_str);
        if self.state.lock().session.is_some() || self.voices.lock().busy {
            return Err(err("请在录制、转写或发言人识别结束后添加声纹。"));
        }
        if !v.enabled {
            return Err(err("请先启用本机声纹识别。"));
        }
        if method == "voiceprints.recordings" || method == "voiceprints.excerpts" {
            let recordings = self.meeting_list.lock().list(&self.meetings)?;
            let mut available = recordings.into_iter().filter(|item| {
                item.file_progress.is_none()
                    && recording_path(&item.directory).ok().flatten().is_some()
            });
            if method == "voiceprints.recordings" {
                return Ok(json!(
                    available
                        .map(|m| json!({"id":m.id,"title":m.title,"started_at":m.started_at}))
                        .collect::<Vec<_>>()
                ));
            }
            let id = p
                .get("meeting_id")
                .and_then(Value::as_str)
                .ok_or_else(stale)?;
            let item = available.find(|x| x.id == id).ok_or_else(stale)?;
            let (_, stamp, _) = original(&item)?;
            let data = Arc::new(Snapshot::load(&item)?);
            let clips = excerpts(&data);
            let token = Uuid::new_v4().to_string();
            let mut response = json!({"token":token,"clips":clips});
            let mut active = self.voice_history.lock();
            active.take();
            let mut history = History {
                token,
                item,
                stamp,
                clips,
                data,
                playback: Default::default(),
                search: None,
                result: None,
            };
            if p.get("auto").and_then(Value::as_bool) == Some(true) {
                match Search::start(
                    self,
                    v,
                    &history,
                    p.get("refresh").and_then(Value::as_bool) == Some(true),
                ) {
                    Ok(task) => {
                        history.search = Some(task);
                        response["analyzing"] = json!(true);
                    }
                    Err(e) => {
                        response["unavailable"] = json!(e.to_string());
                    }
                }
            }
            *active = Some(history);
            return Ok(response);
        }
        let read = |ids: &[usize], name: Option<&str>| {
            let mut cache = self.voice_history.lock();
            let history = cache
                .as_mut()
                .filter(|h| Some(h.token.as_str()) == token)
                .ok_or_else(stale)?;
            Ok::<_, ServiceError>((
                history.item.id.clone(),
                history.item.started_at.clone(),
                history.read(ids, name)?,
            ))
        };
        if method == "voiceprints.preview" {
            let id = p.get("id").and_then(Value::as_u64).ok_or_else(stale)? as usize;
            let (_, _, clips) = read(&[id], None)?;
            return Ok(json!(clips[0].pcm));
        }
        if method != "voiceprints.add" || p.get("revision").and_then(Value::as_i64) != Some(v.rev) {
            return Err(err("声纹库已更新，请重新打开后再试。"));
        }
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .trim()
            .to_owned();
        validate_participants(std::slice::from_ref(&name))?;
        if v.bank
            .people
            .values()
            .any(|x| x.name.to_lowercase() == name.to_lowercase())
        {
            return Err(err("声纹库中已有同名记录，请使用其他姓名。"));
        }
        let folder = self.model_path(v);
        let exe = self.voice_exe();
        if !models(&folder, false) || !exe.is_file() {
            return Err(err("请先安装声纹识别模型和组件。"));
        }
        let (source, started_at, clips) = match (token, p.get("ids"), p.get("clips")) {
            (Some(_), Some(ids), None) => {
                let ids: Vec<usize> = serde_json::from_value(ids.clone()).map_err(|_| invalid())?;
                if !(2..=3).contains(&ids.len()) {
                    return Err(invalid());
                }
                read(&ids, Some(&name))?
            }
            (None, None, Some(raw)) => (
                format!("direct:{}", Uuid::new_v4()),
                lc_meetings::store::utc_now(),
                inline_clips(raw)?,
            ),
            _ => return Err(invalid()),
        };
        // A broken runtime must not keep the service command lock forever.
        let stop = Stop::default();
        let watchdog = stop.clone();
        let (done, wait) = bounded::<()>(1);
        let timer = thread::Builder::new()
            .spawn(move || {
                if wait.recv_timeout(Duration::from_secs(40)) == Err(RecvTimeoutError::Timeout) {
                    watchdog.cancel();
                }
            })
            .map_err(|_| err("无法启动声纹识别，请稍后重试。"))?;
        let samples = Worker::open(&exe, &folder, stop)
            .map_err(|_| err("无法启动声纹识别组件。"))
            .and_then(|mut w| extract(clips, &mut w));
        drop(done);
        let _ = timer.join();
        v.bank
            .enroll_selected(Uuid::new_v4().to_string(), name, &source, &samples?)
            .map_err(err)?;
        if started_at > v.bank.latest {
            v.bank.latest = started_at;
        }
        v.claims.entry(source).or_default();
        v.save(&self.data, false)?;
        if let Some(token) = token {
            self.release_history(token);
        }
        // Discard only recommendations now covered by this person. Keep the
        // current meeting and unrelated unsaved selections in place.
        let mut job = self.voices.lock();
        let before = job.picks.len();
        job.picks
            .retain(|_, picks| v.bank.enrollment_conflict(picks).is_none());
        if before != job.picks.len() {
            let keep: BTreeSet<_> = job.picks.values().flatten().map(|p| p.clip.id).collect();
            job.clips.retain(|id, _| keep.contains(id));
            job.status = job.review_status();
            let event = job.event();
            drop(job);
            self.emit("meeting.voice.status", event);
        }
        Ok(json!(true))
    }
}
