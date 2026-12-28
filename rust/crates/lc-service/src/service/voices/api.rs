use super::*;

#[derive(serde::Serialize)]
struct Assignment<'a> {
    start: f64,
    name: &'a str,
}

// The cropped preview can straddle two turns. A representative may also
// refer to the same underlying sample outside the crop. Check both in the
// preview and again against the authoritative meeting when saving.
fn assignments<'a>(
    state: &'a Speakers,
    entries: &[TranscriptEntry],
    job: &Voices,
    clip: &Sample,
) -> Vec<Assignment<'a>> {
    let mut found = Vec::new();
    for entry in entries {
        if job.split && lane(entry) != Some((clip.id & 1) as usize) {
            continue;
        }
        let overlaps = clip.start < entry.end_seconds && clip.end > entry.start_seconds;
        if (overlaps
            || job.by_entry.get(&entry.id).is_some_and(|s| s.id == clip.id)
            || job.restored_links.get(&entry.id) == Some(&clip.id))
            && let Some(name) = manual(state, entry.id)
        {
            found.push(Assignment {
                start: entry.start_seconds,
                name,
            });
        }
    }
    found
}

impl Voices {
    pub(super) fn correction(
        &self,
        v: &mut Vault,
        id: &str,
        state: &Speakers,
        edited: &Labels,
        entry: i64,
        source_owned: bool,
    ) -> bool {
        let current = self.meeting == id;
        let samples: BTreeSet<_> = edited
            .keys()
            .filter_map(|k| self.by_entry.get(k).map(|x| x.id))
            .collect();
        let mut affected: BTreeSet<_> = edited.keys().copied().collect();
        if current {
            affected.extend(
                self.by_entry
                    .iter()
                    .filter_map(|(&k, x)| samples.contains(&x.id).then_some(k)),
            );
        }
        // Reaffirming a name is not a reason to discard a supported sample.
        let reaffirmed = state
            .labels
            .get(&entry)
            .filter(|l| l.manual)
            .and_then(|l| person(&v.bank, &l.name));
        if let Some(k) = reaffirmed.as_ref()
            && let Some(claims) = v.claims.get(id)
        {
            let conflicts: BTreeSet<_> = self
                .by_entry
                .iter()
                .filter(|(i, x)| {
                    current
                        && samples.contains(&x.id)
                        && manual(state, **i).is_some_and(|n| n != v.bank.people[k].name)
                })
                .map(|(_, x)| x.id)
                .collect();
            affected.retain(|i| {
                claims.get(i) != Some(k)
                    || current
                        && self
                            .by_entry
                            .get(i)
                            .is_some_and(|s| conflicts.contains(&s.id))
            });
        }
        let changed = v.revoke(id, affected.into_iter());
        let Some(x) = self
            .by_entry
            .get(&entry)
            .filter(|_| current && v.enabled && source_owned)
        else {
            return changed;
        };
        let Some(label) = state.labels.get(&entry).filter(|l| l.manual && l.reference) else {
            return changed;
        };
        let Some(k) = reaffirmed else {
            return changed;
        };
        let linked: Vec<_> = self
            .by_entry
            .iter()
            .filter_map(|(&i, r)| (r.id == x.id).then_some(i))
            .collect();
        if linked
            .iter()
            .any(|&i| manual(state, i).is_some_and(|name| name != label.name))
            || !v.bank.nominate(&k, id, x)
        {
            return changed;
        }
        let claims = v.claims.entry(id.into()).or_default();
        claims.retain(|entry, owner| {
            if owner != &k {
                return true;
            }
            if let Some(votes) = v.votes.get(id) {
                return votes.contains(entry);
            }
            // Old snapshots had one ledger. Preserve votes that cannot be
            // reconstructed from the current review, but drop stale nominees.
            v.bank.people[&k].samples.iter().any(|e| {
                e.support.contains(id)
                    && self
                        .by_entry
                        .get(entry)
                        .is_none_or(|r| (0.60..0.995).contains(&r.similarity(&e.sample)))
            })
        });
        claims.extend(linked.into_iter().map(|i| (i, k.clone())));
        true
    }

    pub(super) fn in_review(&self, state: &Speakers, entry: i64, group: u32) -> bool {
        self.reviewed.get(&entry) == Some(&group)
            && state.effective_group(entry) == Some((true, group))
            && manual(state, entry).is_none()
    }
}
impl Shared {
    pub(in super::super) fn voice_publish(&self, store: &MeetingStore, s: Speakers, export: bool) {
        let mut state = self.state.lock();
        if let Some(m) = state
            .meeting
            .as_mut()
            .filter(|m| std::ptr::eq(m.store.as_ref(), store))
        {
            m.data.speakers = Some(s.clone());
            let id = m.data.metadata.id.clone();
            self.emit_locked(
                &mut state,
                "meeting.speakers",
                json!({"meeting_id":id,"speakers":s}),
            );
        }
        drop(state);
        if export {
            self.publish_export(store.directory(), store.export_error(), true)
        }
    }
    pub(super) fn model_path(&self, v: &Vault) -> PathBuf {
        v.models.clone().unwrap_or_else(|| {
            self.model_manager
                .settings()
                .storage(self.data.parent().unwrap())
                .join("speakers")
        })
    }
    pub(in super::super) fn launch_voices(
        self: &Arc<Self>,
        store: Arc<MeetingStore>,
        live: bool,
        restore: bool,
    ) -> Result<()> {
        if live {
            self.stop_voices(true);
        }
        let v = Vault::load(&self.data)?;
        let model = self.model_path(&v);
        let exe = self.voice_exe();
        if !v.enabled {
            if live {
                if exe.is_file() && models(&model, true) {
                    self.voices.lock().paths = Some((exe, model));
                }
                return Ok(());
            }
            if restore {
                return Err(err("请先启用本机声纹识别，再添加声纹。"));
            }
        }
        if !exe.is_file() {
            return Err(err(
                "缺少声纹识别组件（voice-worker.exe），请修复安装后再试。",
            ));
        }
        if !models(&model, !live) {
            return Err(model_error());
        }
        let meta = store.metadata()?;
        if !live
            && meta
                .file_progress
                .as_ref()
                .is_some_and(|f| !f.eof || meta.status != "ended")
        {
            return Err(err("请先完成本次转写。"));
        }
        if !live
            && recording_path(store.directory())?.is_none()
            && store.voice_file_source()?.is_none()
        {
            return Err(err("找不到录音或导入的原文件，已保留上次的识别结果。"));
        }
        let (tx, rx) = bounded(10);
        if !live {
            let reuse = self.voices.lock().meeting == meta.id;
            self.stop_voices(!reuse);
        }
        let lease = self.analysis_lease(store.directory())?;
        let mut job = self.voices.lock();
        job.directory = Some(store.directory().to_owned());
        job.stop = Stop::default();
        job.meeting = meta.id;
        job.busy = true;
        job.percent = None;
        job.tx = live.then_some(tx);
        job.paths = (live && models(&model, true)).then(|| (exe.clone(), model.clone()));
        job.status = if restore {
            "正在加载发言片段…"
        } else if live {
            "正在识别发言人…"
        } else {
            "正在准备识别发言人…"
        }
        .into();
        let task = Task {
            anonymous: !v.enabled,
            owner: Arc::downgrade(self),
            store,
            generation: job.generation,
            stop: job.stop.clone(),
            model,
            exe,
            revision: v.rev,
            bank: if v.enabled { v.bank } else { Bank::default() },
        };
        let worker = thread::Builder::new()
            .name("speaker-analysis".into())
            .spawn(move || {
                // Announce preparation before loading the worker or decoding a long meeting.
                task.update(|_| {});
                let result = catch_unwind(AssertUnwindSafe(|| {
                    if restore {
                        task.restore()
                    } else {
                        task.run(rx)
                    }
                }))
                .unwrap_or_else(|_| Err(model_error()));
                drop(lease);
                task.update(|j| {
                    j.tx = None;
                    j.busy = false;
                    j.percent = None;
                    if let Err(e) = result {
                        j.status = e.message
                    }
                });
            })
            .map_err(|_| {
                job.interrupt();
                err("无法开始识别发言人。")
            })?;
        job.worker = Some(worker);
        Ok(())
    }
}
impl DesktopService {
    pub(in super::super) fn voices_api(
        &self,
        method: &str,
        p: &Map<String, Value>,
    ) -> Result<Value> {
        let sh = &self.shared;
        let _lock = sh.commands.lock();
        if sh.state.lock().closing {
            return Err(err("应用正在退出"));
        }
        let invalid = || err("无法完成这次操作，请重新打开窗口再试。");
        let text = |key: &str| p.get(key).and_then(Value::as_str).ok_or_else(invalid);
        let integer = |key: &str| p.get(key).and_then(Value::as_i64).ok_or_else(invalid);
        let name = || {
            let name = text("name")?.trim().to_owned();
            validate_participants(std::slice::from_ref(&name))?;
            Ok::<String, ServiceError>(name)
        };
        if method == "voiceprints.recommendations" {
            return sh.recommendations(
                text("token")?,
                p.get("cancel").and_then(Value::as_bool) == Some(true),
            );
        }
        if method == "voiceprints.release" {
            sh.release_history(text("token")?);
            return Ok(json!(true));
        }
        let mut v = Vault::load(&sh.data)?;
        if matches!(
            method,
            "voiceprints.recordings" | "voiceprints.excerpts" | "voiceprints.preview" | "voiceprints.add"
        ) {
            return sh.library_action(method, p, &mut v);
        }
        if method == "voiceprints.list" {
            let folder = sh.model_path(&v);
            let runtime_ready = sh.voice_exe().is_file();
            let people:Vec<_>=v.bank.people.iter().map(|(id,a)|json!({"id":id,"name":a.name,"samples":a.samples.iter().map(|e|json!({"tier":if e.core{"核心"}else if e.trusted(){"稳定"}else{"候选"},"score":e.total(),"seconds":e.sample.seconds,"support":e.support.len(),"corrected":e.corrected})).collect::<Vec<_>>() })).collect();
            let restore_meeting = sh.current_store().and_then(|store| {
                {
                    let job = sh.voices.lock();
                    if job.busy || !job.picks.is_empty() {
                        return None;
                    }
                }
                if !store.has_review_index().unwrap_or(false) {
                    return None;
                }
                store.metadata().ok().map(|m| m.id)
            });
            let state = sh.state.lock();
            let job = sh.voices.lock();
            let meeting = state
                .meeting
                .as_ref()
                .map(|m| &m.data)
                .filter(|m| m.metadata.id == job.meeting);
            let mut groups = Vec::with_capacity(job.picks.len());
            for (group, picks) in &job.picks {
                let mut items = Vec::with_capacity(picks.len());
                for pick in picks {
                    let r = &pick.clip;
                    let assigned = if let Some(m) = meeting
                        && let Some(s) = &m.speakers
                    {
                        assignments(s, &m.entries, &job, r)
                    } else {
                        Vec::new()
                    };
                    items.push(json!({
                        "id":r.id, "start":r.start, "end":r.end, "quality":r.quality,
                        "seconds":r.seconds, "score":pick.score, "agreement":pick.agreement,
                        "margin":pick.margin, "audio":job.clips.contains_key(&r.id),
                        "assigned":assigned
                    }));
                }
                groups.push(json!({"group": group, "items": items}));
            }
            drop(state);
            return Ok(
                json!({"restore_meeting":restore_meeting,"download":sh.model_manager.download_state(),"revision":v.rev,"enabled":v.enabled,"models":folder,"runtime_ready":runtime_ready,"ready":models(&folder,false)&&runtime_ready,"full":models(&folder,true)&&runtime_ready,"people":people,"groups":groups,"undo":v.undoable,"meeting":job.meeting,"generation":job.generation,"busy":job.busy,"status":job.status(),"percent":job.percent}),
            );
        }
        if matches!(
            method,
            "speakers.analyze"
                | "speakers.cancel"
                | "speakers.correct"
                | "voiceprints.enroll"
                | "voiceprints.clip"
        ) {
            let id = text("meeting_id")?;
            self.check_meeting_id(id)?;
            let store = sh.meeting_store()?;
            if method == "speakers.analyze" {
                if sh.state.lock().session.is_some() || sh.voices.lock().busy {
                    return Err(err("请等待当前任务完成"));
                }
                sh.launch_voices(
                    store,
                    false,
                    p.get("restore").and_then(Value::as_bool).unwrap_or(false),
                )?;
                return Ok(json!(true));
            }
            if method == "speakers.correct" {
                let s = store.speakers()?.ok_or_else(invalid)?;
                let entry = integer("entry_id")?;
                if integer("revision")? != s.settings.revision as i64 {
                    return Err(err("该会议已更新，请重新打开"));
                }
                let group = s.effective_group(entry).ok_or_else(invalid)?;
                let scope = text("scope")?;
                if scope == "rename" {
                    let updated = store.rename_speaker(
                        s.settings.revision,
                        entry,
                        text("identity")?,
                        &name()?,
                    )?;
                    sh.voice_publish(&store, updated.clone(), true);
                    return Ok(json!(updated));
                }
                if scope == "move" {
                    let target = p
                        .get("target_group")
                        .map(|_| {
                            integer("target_group")
                                .and_then(|n| u32::try_from(n).map_err(|_| invalid()))
                        })
                        .transpose()?;
                    let anchor = p.get("anchor").map(|_| integer("anchor")).transpose()?;
                    let updated = store.move_speaker_with(
                        s.settings.revision,
                        entry,
                        target,
                        anchor,
                        |db, updated| {
                            let edited = [(entry, VoiceLabel::default())].into();
                            if v.bank.processed.contains(id)
                                && sh
                                    .voices
                                    .lock()
                                    .correction(&mut v, id, updated, &edited, entry, false)
                            {
                                v.coupled_save(db, &sh.data, true)?;
                            }
                            Ok(())
                        },
                    )?;
                    sh.voice_publish(&store, updated.clone(), true);
                    return Ok(json!(updated));
                }
                // Read source metadata before opening the meeting transaction.
                let source_owned =
                    v.enabled && v.bank.processed.contains(id) && v.first_source(id, &store)?;
                let mut sync_voice =
                    |db: &rusqlite::Connection, updated: &Speakers, labels: &Labels| {
                        if v.bank.processed.contains(id)
                            && sh.voices.lock().correction(
                                &mut v,
                                id,
                                updated,
                                labels,
                                entry,
                                source_owned,
                            )
                        {
                            v.coupled_save(db, &sh.data, true)?;
                        }
                        Ok(())
                    };
                let rev = s.settings.revision;
                if scope == "undo_group" {
                    let updated = store.undo_speaker_group_with(rev, entry, sync_voice)?;
                    sh.voice_publish(&store, updated.clone(), true);
                    return Ok(json!(updated));
                }
                let whole = matches!(scope, "group" | "merge");
                let pinned = |i: i64| {
                    s.labels
                        .get(&i)
                        .is_some_and(|l| l.manual && l.reference && !l.group_reference)
                };
                if whole && (group.1 == 0 || pinned(entry)) {
                    return Err(err("请选择组内尚未单独指定姓名的发言。"));
                }
                let target = (scope == "merge").then(|| integer("anchor")).transpose()?;
                let n = if let Some(anchor) = target {
                    let dest = s.effective_group(anchor).ok_or_else(invalid)?;
                    if !group.0
                        || !dest.0
                        || dest.1 == 0
                        || dest == group
                        || s.settings.review_links.contains_key(&anchor)
                    {
                        return Err(err("请选择另一个会后分组。"));
                    }
                    // Never copy a single exception onto the whole group.
                    // A mixed destination must be disambiguated first.
                    let key = s.identity(anchor).ok_or_else(invalid)?;
                    if s.turns.keys().any(|&id| {
                        s.effective_group(id) == Some(dest) && s.identity(id).as_ref() != Some(&key)
                    }) {
                        return Err(err("目标分组有多个发言人，请先为该组指定发言人。"));
                    }
                    key.strip_prefix("name:").unwrap_or_default().to_owned()
                } else {
                    match scope {
                        "reset" => String::new(),
                        "entry" | "group" => name()?,
                        _ => return Err(invalid()),
                    }
                };
                let mut labels = Labels::new();
                for &i in s.turns.keys().filter(|&&i| {
                    i == entry || whole && s.effective_group(i) == Some(group) && !pinned(i)
                }) {
                    labels.insert(
                        i,
                        VoiceLabel {
                            reviewed: false,
                            group: s.labels.get(&i).map_or(s.turns[&i], |l| l.group),
                            name: n.clone(),
                            manual: !n.is_empty(),
                            reference: i == entry && matches!(scope, "entry" | "group"),
                            group_reference: i == entry && scope == "group",
                            suggestion: String::new(),
                        },
                    );
                }
                let before = |db: &rusqlite::Connection, updated: &Speakers| {
                    sync_voice(db, updated, &labels)
                };
                let updated = if let Some(anchor) = target {
                    store.merge_review_groups_with(rev, entry, anchor, &labels, before)?
                } else if whole {
                    store.save_group_rename_with(rev, entry, &labels, before)?
                } else {
                    store.save_corrections_with(rev, &labels, before)?
                };
                sh.voice_publish(&store, updated.clone(), true);
                return Ok(json!(updated));
            }
            let mut job = sh.voices.lock();
            if job.meeting != id || integer("generation")? != job.generation as i64 {
                return Err(invalid());
            }
            if method == "speakers.cancel" {
                if !job.busy {
                    return Err(err("识别已结束，请重新打开窗口查看结果。"));
                }
                drop(job);
                sh.stop_voices(false);
                let event = {
                    let mut job = sh.voices.lock();
                    job.status = "已停止识别发言人".into();
                    job.event()
                };
                sh.emit("meeting.voice.status", event);
                return Ok(json!(true));
            }
            if method == "voiceprints.clip" {
                return Ok(json!(job.clips.get(&integer("id")?).ok_or_else(invalid)?));
            }
            if job.busy || !v.enabled || integer("revision")? != v.rev {
                return Err(invalid());
            }
            let g = u32::try_from(integer("group")?).map_err(|_| invalid())?;
            let items = job.picks.get(&g).ok_or_else(invalid)?;
            let ids: Vec<i64> = serde_json::from_value(p.get("ids").ok_or_else(invalid)?.clone())
                .map_err(|_| invalid())?;
            let selected: Vec<_> = items
                .iter()
                .filter(|r| ids.contains(&r.clip.id))
                .cloned()
                .collect();
            let n = name()?;
            let state = store.speakers()?.ok_or_else(invalid)?;
            if ids.len() != selected.len() {
                return Err(err("发言片段已更新，请重新选择。"));
            }
            let entries = store.entries(0, None)?;
            for pick in &selected {
                if let Some(assigned) = assignments(&state, &entries, &job, &pick.clip)
                    .into_iter()
                    .find(|a| a.name != n)
                {
                    let start = lc_meetings::store::timestamp(pick.clip.start);
                    let reason = if assigned.name.is_empty() {
                        "已手动分组".to_owned()
                    } else {
                        format!("已标为「{}」", assigned.name)
                    };
                    let at = lc_meetings::store::timestamp(assigned.start);
                    return Err(err(&format!(
                        "{start} 的片段无法保存。{at} 开始的发言{reason}。请取消勾选该片段，或先更正发言人。"
                    )));
                }
            }
            if !v.first_source(id, &store)? {
                return Err(err(
                    "此录音已在另一场会议中用于声纹识别。请在原会议中保存声纹。",
                ));
            }
            if let Some(existing) = v.bank.enrollment_conflict(&selected) {
                return Err(err(&format!(
                    "所选片段与「{existing}」的声纹相似。请核对发言人后重新选择。"
                )));
            }
            if !v
                .bank
                .enroll(Uuid::new_v4().to_string(), n.clone(), id, &selected)
            {
                return Err(err(
                    "请选择同一人的 2～3 段不同发言，姓名不能与声纹库中的姓名重复。",
                ));
            }
            let meta = store.metadata()?;
            v.bank.latest = v.bank.latest.max(meta.started_at);
            v.claims.entry(id.into()).or_default();
            let labels: Labels = state
                .labels
                .iter()
                .filter(|(k, l)| {
                    job.in_review(&state, **k, g) && (l.name.is_empty() || l.name == n)
                })
                .map(|(&k, l)| {
                    (
                        k,
                        VoiceLabel {
                            reviewed: false,
                            group: l.group,
                            name: n.clone(),
                            manual: true,
                            reference: l.reference,
                            group_reference: l.group_reference,
                            suggestion: String::new(),
                        },
                    )
                })
                .collect();
            let keep: BTreeSet<_> = job
                .picks
                .iter()
                .filter_map(|(&group, items)| {
                    (group != g && v.bank.enrollment_conflict(items).is_none()).then_some(group)
                })
                .collect();
            let index = store
                .review_index()?
                .as_deref()
                .map(|s| restore::remaining(s, &keep))
                .transpose()?;
            let save = |db: &rusqlite::Connection| {
                if let Some(value) = &index {
                    MeetingStore::set_review_index(db, value.as_deref())?;
                }
                v.coupled_save(db, &sh.data, false)
            };
            let result = if labels.is_empty() {
                if index.is_some() {
                    store.update_review_index_with(save)?;
                } else {
                    v.save(&sh.data, false)?;
                }
                None
            } else {
                Some(
                    store.save_corrections_with(state.settings.revision, &labels, |db, _| {
                        save(db)
                    })?,
                )
            };
            job.picks.retain(|group, _| keep.contains(group));
            let remaining: BTreeSet<_> = job.picks.values().flatten().map(|p| p.clip.id).collect();
            job.clips.retain(|id, _| remaining.contains(id));
            job.status = job.review_status();
            if !remaining.is_empty() && index.is_none() {
                job.status
                    .push_str(" 如需添加声纹，请在切换会议或退出前保存。");
            }
            let event = job.event();
            drop(job);
            sh.emit("meeting.voice.status", event);
            if let Some(result) = result {
                sh.voice_publish(&store, result, true);
            }
            return Ok(json!(true));
        }
        if integer("revision")? != v.rev {
            return Err(err("声纹库已更新，请重新打开后再试。"));
        }
        if sh.voices.lock().busy {
            return Err(err("请等待发言人识别完成，或先停止识别。"));
        }
        match method {
            "voiceprints.download" => {
                sh.model_manager.download_voices(sh.model_path(&v))?;
            }
            "voiceprints.configure" => {
                if sh.model_manager.busy() {
                    return Err(err("请等待模型下载完成"));
                }
                let folder = PathBuf::from(text("models")?);
                if !folder.is_absolute() {
                    return Err(invalid());
                }
                v.models = Some(folder);
                v.enabled = p
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or_else(invalid)?;
                v.save(&sh.data, true)?;
                sh.stop_voices(true);
            }
            "voiceprints.undo" => v.undo(&sh.data)?,
            "voiceprints.forget" => {
                let removed = text("person")?;
                if v.bank.people.remove(removed).is_none() {
                    return Err(invalid());
                }
                for (meeting, claims) in &mut v.claims {
                    claims.retain(|_, key| key != removed);
                    if let Some(votes) = v.votes.get_mut(meeting) {
                        votes.retain(|id| claims.contains_key(id));
                    }
                }
                v.save(&sh.data, true)?;
                sh.stop_voices(true);
            }
            "voiceprints.rename" => {
                let n = name()?;
                if v.bank
                    .people
                    .values()
                    .any(|a| a.name.to_lowercase() == n.to_lowercase())
                {
                    return Err(err("声纹库中已存在同名记录，请使用其他姓名。"));
                }
                v.bank
                    .people
                    .get_mut(text("person")?)
                    .ok_or_else(invalid)?
                    .name = n;
                v.save(&sh.data, false)?;
            }
            _ => return Err(invalid()),
        }
        Ok(json!(true))
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    #[test]
    fn partial_clip_checks_actual_intersection_even_without_a_representative() {
        let mut state = Speakers::default();
        state.labels.insert(
            1,
            VoiceLabel {
                manual: true,
                name: "甲".into(),
                ..Default::default()
            },
        );
        let rows = [TranscriptEntry {
            id: 1,
            start_seconds: 0.,
            end_seconds: 10.,
            text: String::new(),
            source_key: String::new(),
        }];
        let pick = |start| Pick {
            clip: Sample {
                id: 9,
                start,
                end: start + 4.,
                seconds: 4.,
                quality: 1.,
                vector: vec![],
                overlap: false,
            },
            score: 0.,
            agreement: 0.,
            margin: 0.,
        };
        let samples = Voices::default();
        let for_clip = |start| assignments(&state, &rows, &samples, &pick(start).clip);
        assert!(for_clip(12.).is_empty());
        assert_eq!(for_clip(9.99)[0].name, "甲");
        assert!(for_clip(10.).is_empty());
        assert_eq!(for_clip(1.)[0].name, "甲");
        let linked = Voices {
            by_entry: [(1, pick(0.).clip)].into(),
            ..Default::default()
        };
        assert_eq!(
            assignments(&state, &rows, &linked, &pick(12.).clip)[0].name,
            "甲"
        );
    }
}
