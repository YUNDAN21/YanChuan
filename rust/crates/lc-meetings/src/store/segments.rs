//! User-defined turn boundaries. Transcript ids remain stable. Only the
//! positions used for reading and summary checkpoints change.
use super::{
    Connection, ENTRIES, MeetingError, MeetingStore, Result, Speakers, TranscriptEntry, Uuid,
    VoiceLabel, db_error, edits, entries_locked, metadata_locked, params, speakers,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq, Default)]
pub struct SegmentInfo {
    pub revision: i64,
    pub undo: Option<String>,
    pub affected: Vec<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentEdit {
    pub entry_id: i64,
    pub revision: u32,
    pub layout: i64,
    pub speakers: Option<u64>,
    pub action: SegmentAction,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SegmentAction {
    Split {
        offset: u32,
        at: f64,
        left: SegmentSpeaker,
        right: SegmentSpeaker,
    },
    Merge {
        next: i64,
        next_revision: u32,
        speaker: SegmentSpeaker,
    },
    Undo,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SegmentSpeaker {
    Keep,
    Unknown,
    Name { name: String },
    Group { group: u32 },
    Review { anchor: i64 },
}

fn error(s: &str) -> MeetingError {
    MeetingError::request_failed(s)
}
fn stale() -> MeetingError {
    error("转写或发言人已更新，请重新打开会议后再试。")
}
fn table(db: &Connection, name: &str) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [name],
        |r| r.get(0),
    )
    .map_err(db_error)
}
pub(super) fn enabled(db: &Connection) -> Result<bool> {
    table(db, "transcript_order")
}
pub(super) fn query(db: &Connection) -> Result<&'static str> {
    Ok(if enabled(db)? {
        "SELECT t.id,t.source_key,t.start_seconds,t.end_seconds,t.text FROM transcript_order o
       JOIN transcript t ON t.id=o.entry_id WHERE o.pos>? AND o.pos<=? ORDER BY o.pos"
    } else {
        ENTRIES
    })
}

fn initialize(db: &Connection) -> Result<()> {
    if !enabled(db)? {
        db.execute_batch("CREATE TABLE transcript_order(entry_id INTEGER PRIMARY KEY REFERENCES transcript(id),pos INTEGER NOT NULL UNIQUE);
            INSERT INTO transcript_order SELECT id,id FROM transcript;
            CREATE TABLE transcript_layout(id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, high_id INTEGER NOT NULL,
                action TEXT, first_id INTEGER, second_id INTEGER, speaker_revision INTEGER, cursor INTEGER, saved TEXT);
            INSERT INTO transcript_layout(id,revision,high_id) SELECT 1,0,MAX(id) FROM transcript;").map_err(db_error)?;
    }
    Ok(())
}

// Only one undo slot. Never overwrite later text, name or summary changes.
pub(super) fn info(db: &Connection) -> Result<SegmentInfo> {
    if !enabled(db)? {
        return Ok(SegmentInfo::default());
    }
    let (revision,kind,first,second,speaker_rev,cursor):(i64,Option<String>,Option<i64>,Option<i64>,Option<i64>,Option<i64>)=
        db.query_row("SELECT revision,action,first_id,second_id,speaker_revision,cursor FROM transcript_layout WHERE id=1",[],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(db_error)?;
    let mut state = SegmentInfo {
        revision,
        ..Default::default()
    };
    if let Some(kind) = kind
        && cursor == Some(metadata_locked(db)?.summary_cursor)
    {
        let current = if table(db, "speaker_settings")? {
            let data: String = db
                .query_row("SELECT settings FROM speaker_settings", [], |r| r.get(0))
                .map_err(db_error)?;
            Some(
                serde_json::from_str::<super::SpeakerEdit>(&data)
                    .map_err(|_| stale())?
                    .revision,
            )
        } else {
            None
        };
        if current == speaker_rev.map(|x| x as u64) {
            state.undo = Some(kind);
            state.affected = first.into_iter().chain(second).collect();
        }
    }
    Ok(state)
}
pub(super) fn text_changed(db: &Connection, id: i64) -> Result<()> {
    if enabled(db)? {
        db.execute(
            "UPDATE transcript_layout SET action=NULL,saved=NULL WHERE first_id=?1 OR second_id=?1",
            [id],
        )
        .map_err(db_error)?;
    }
    Ok(())
}

// Only these rows are replaced. Preserve spelling history, provenance and
// continuation links for undo, without copying the recording or the meeting.
const ROWS: &[(&str, &str)] = &[
    ("transcript", "id"),
    ("transcript_original", "entry_id"),
    ("transcript_first_pass", "entry_id"),
    ("transcript_suggestion", "entry_id"),
    ("transcript_edits", "entry_id"),
    ("speaker_turns", "entry_id"),
    ("speaker_labels", "entry_id"),
    ("speaker_automatic", "entry_id"),
    ("speaker_sources", "entry_id"),
    ("speaker_continuations", "entry_id"),
];

#[derive(Serialize, Deserialize)]
struct Saved {
    position: i64,
    rows: BTreeMap<String, Vec<Vec<serde_json::Value>>>,
    settings: Option<super::SpeakerEdit>,
    ids: Vec<i64>,
}
fn condition(table: &str, field: &str) -> String {
    if table == "speaker_continuations" {
        "entry_id IN (?1,?2) OR previous IN (?1,?2)".into()
    } else {
        format!("{field} IN (?1,?2)")
    }
}
fn snapshot(
    db: &Connection,
    position: i64,
    ids: Vec<i64>,
    state: &Option<Speakers>,
) -> Result<Saved> {
    let mut saved = Saved {
        position,
        settings: state.as_ref().map(|s| s.settings.clone()),
        rows: BTreeMap::new(),
        ids,
    };
    for &(name, field) in ROWS {
        if !table(db, name)? {
            continue;
        }
        let mut q = db
            .prepare(&format!(
                "SELECT * FROM {name} WHERE {}",
                condition(name, field)
            ))
            .map_err(db_error)?;
        let columns = q.column_count();
        let rows = q
            .query_map(params![saved.ids[0], saved.ids.get(1)], |r| {
                use rusqlite::types::ValueRef;
                (0..columns)
                    .map(|i| {
                        Ok(match r.get_ref(i)? {
                            ValueRef::Null => serde_json::Value::Null,
                            ValueRef::Text(_) => serde_json::Value::String(r.get(i)?),
                            ValueRef::Real(x) => serde_json::Value::from(x),
                            ValueRef::Integer(x) => serde_json::Value::from(x),
                            _ => return Err(rusqlite::Error::InvalidQuery),
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        saved.rows.insert(name.into(), rows);
    }
    Ok(saved)
}
fn restore(db: &Connection, saved: &Saved) -> Result<()> {
    use rusqlite::types::Value;
    for &(name, _) in ROWS {
        let Some(rows) = saved.rows.get(name) else {
            continue;
        };
        for row in rows {
            let values = row
                .iter()
                .map(|v| {
                    Ok(match v {
                        serde_json::Value::Null => Value::Null,
                        serde_json::Value::String(s) => Value::Text(s.clone()),
                        serde_json::Value::Number(n) if n.is_i64() => {
                            Value::Integer(n.as_i64().unwrap())
                        }
                        serde_json::Value::Number(n) => Value::Real(n.as_f64().ok_or_else(stale)?),
                        _ => return Err(stale()),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let slots = vec!["?"; values.len()].join(",");
            db.execute(
                &format!("INSERT INTO {name} VALUES({slots})"),
                rusqlite::params_from_iter(values),
            )
            .map_err(db_error)?;
        }
    }
    Ok(())
}
fn remove_rows(db: &Connection, ids: &[i64]) -> Result<()> {
    db.execute(
        "DELETE FROM transcript_order WHERE entry_id IN (?1,?2)",
        params![ids[0], ids.get(1)],
    )
    .map_err(db_error)?;
    if table(db, "speaker_review_links")? {
        db.execute("DELETE FROM speaker_review_links", [])
            .map_err(db_error)?;
    }
    for &(name, field) in ROWS.iter().rev() {
        if table(db, name)? {
            db.execute(
                &format!("DELETE FROM {name} WHERE {}", condition(name, field)),
                params![ids[0], ids.get(1)],
            )
            .map_err(db_error)?;
        }
    }
    Ok(())
}
fn shift(db: &Connection, pos: i64, delta: i64) -> Result<()> {
    db.execute("UPDATE transcript_order SET pos=-pos WHERE pos>?", [pos])
        .map_err(db_error)?;
    db.execute(
        "UPDATE transcript_order SET pos=-pos+? WHERE pos<0",
        [delta],
    )
    .map_err(db_error)?;
    // Move summary ranges only inside an already summarized region.
    // Never put part of a pending sentence behind the summary cursor.
    if metadata_locked(db)?.summary_cursor >= pos {
        if delta < 0
            && db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM summary WHERE last_entry=?)",
                    [pos],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(db_error)?
        {
            return Err(error("两句分属不同的总结范围，无法合并。"));
        }
        db.execute("UPDATE summary SET first_entry=CASE WHEN first_entry>?1 THEN first_entry+?2 ELSE first_entry END,last_entry=-last_entry WHERE last_entry>=?1",params![pos,delta]).map_err(db_error)?;
        db.execute(
            "UPDATE summary SET last_entry=-last_entry+? WHERE last_entry<0",
            [delta],
        )
        .map_err(db_error)?;
        db.execute(
            "UPDATE meeting SET summary_cursor=summary_cursor+?",
            [delta],
        )
        .map_err(db_error)?;
    }
    Ok(())
}

fn add_row(db: &Connection, pos: i64, entry: &TranscriptEntry) -> Result<()> {
    db.execute(
        "INSERT INTO transcript(id,source_key,start_seconds,end_seconds,text) VALUES(?,?,?,?,?)",
        params![
            entry.id,
            entry.source_key,
            entry.start_seconds,
            entry.end_seconds,
            entry.text
        ],
    )
    .map_err(db_error)?;
    place(db, pos, entry.id)
}
fn place(db: &Connection, pos: i64, id: i64) -> Result<()> {
    db.execute(
        "INSERT INTO transcript_order(entry_id,pos) VALUES(?,?)",
        params![id, pos],
    )
    .map_err(db_error)?;
    Ok(())
}
fn mark(db: &Connection, entry: &TranscriptEntry, previous: u32) -> Result<()> {
    let (old, head) = edits::position(db, entry.id)?;
    let revision = previous.max(old).checked_add(1).ok_or_else(stale)?;
    // Establish a fresh spelling baseline. Text undo must never paste the
    // old sentence back into just one half of a split.
    if old == 0 && revision > 1 {
        db.execute(
            "INSERT INTO transcript_edits VALUES(?,1,?,0,0)",
            params![entry.id, entry.text],
        )
        .map_err(db_error)?;
    }
    db.execute(
        "INSERT INTO transcript_edits VALUES(?,?,?,?,?)",
        params![entry.id, revision, entry.text, head, head],
    )
    .map_err(db_error)?;
    Ok(())
}
fn source(e: &TranscriptEntry) -> Option<super::TurnSource> {
    if e.source_key.starts_with("live:mic:") {
        Some(super::TurnSource::Microphone)
    } else if e.source_key.starts_with("live:system:") {
        Some(super::TurnSource::System)
    } else {
        None
    }
}
fn table_has_label(db: &Connection, id: i64) -> Result<bool> {
    if !table(db, "speaker_labels")? {
        return Ok(false);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_labels WHERE entry_id=?)",
        [id],
        |r| r.get(0),
    )
    .map_err(db_error)
}
fn assign(
    db: &Connection,
    old: &Speakers,
    settings: &mut super::SpeakerEdit,
    first: &TranscriptEntry,
    id: i64,
    choice: SegmentSpeaker,
    removed: Option<i64>,
) -> Result<()> {
    let source = old
        .sources
        .get(&first.id)
        .copied()
        .or_else(|| source(first));
    let mut group = old.turns.get(&first.id).copied().unwrap_or(0);
    let mut label = old.labels.get(&first.id).cloned().unwrap_or(VoiceLabel {
        group,
        ..Default::default()
    });
    let keep = matches!(choice, SegmentSpeaker::Keep);
    if id != first.id {
        group = 0;
        label = VoiceLabel::default();
    }
    if !keep {
        settings.overrides.remove(&id);
        settings.review_links.remove(&id);
    }
    let write = match choice {
        SegmentSpeaker::Keep => {
            if id != first.id {
                return Err(stale());
            }
            old.labels.contains_key(&first.id)
        }
        SegmentSpeaker::Unknown => {
            // A new anonymous turn may be analysed later, but must not
            // inherit the previous speaker's label or spelling correction.
            label.name.clear();
            label.suggestion.clear();
            label.manual = false;
            label.reference = false;
            label.group_reference = false;
            if settings.review_links.values().any(|&anchor| anchor == id)
                || (group != 0 && settings.overrides.values().any(|&g| g == group))
            {
                settings.overrides.insert(id, 0);
                true
            } else {
                group = 0;
                false
            }
        }
        SegmentSpeaker::Name { name } => {
            super::validate_participants(std::slice::from_ref(&name))?;
            label.name = name;
            label.suggestion.clear();
            label.manual = true;
            label.reference = true;
            label.group_reference = false;
            true
        }
        SegmentSpeaker::Group { group } => {
            if group == 0
                || !old
                    .turns
                    .values()
                    .chain(old.settings.overrides.values())
                    .any(|&g| g == group)
            {
                return Err(stale());
            }
            settings.overrides.insert(id, group);
            label.manual = false;
            label.name.clear();
            label.suggestion.clear();
            label.reference = false;
            label.group_reference = false;
            label.reviewed
        }
        SegmentSpeaker::Review { anchor } => {
            if !matches!(old.effective_group(anchor), Some((true, 1..)))
                || old.settings.review_links.contains_key(&anchor)
            {
                return Err(stale());
            }
            if anchor == id
                || Some(anchor) == removed
                || (anchor == first.id
                    && (settings.review_links.contains_key(&anchor)
                        || !table_has_label(db, anchor)?))
            {
                label = old.labels.get(&anchor).cloned().ok_or_else(stale)?;
                group = 0;
                label.manual = false;
                label.name.clear();
                label.suggestion.clear();
                label.reference = false;
                label.group_reference = false;
                true
            } else {
                settings.review_links.insert(id, anchor);
                false
            }
        }
    };
    if let Some(&target) = settings.overrides.get(&id)
        && (1..=32).contains(&target)
        && removed.is_some_and(|next| old.turns.get(&next) == Some(&target))
        && !old
            .turns
            .iter()
            .any(|(&k, &v)| Some(k) != removed && v == target)
    {
        // The selected original group lost its last member during the merge.
        group = target;
    }
    speakers::append(db, id, group, source)?;
    if write {
        db.execute_batch("CREATE TABLE IF NOT EXISTS speaker_labels(entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id), label TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS speaker_automatic(entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),label TEXT NOT NULL)").map_err(db_error)?;
        let data = serde_json::to_string(&label).map_err(|_| stale())?;
        db.execute("INSERT INTO speaker_labels VALUES(?,?)", params![id, data])
            .map_err(db_error)?;
    }
    Ok(())
}
fn save_speakers(db: &Connection, mut settings: super::SpeakerEdit, revision: u64) -> Result<u64> {
    settings.revision = revision.checked_add(1).ok_or_else(stale)?;
    let turns = db
        .prepare("SELECT entry_id,speaker FROM speaker_turns")
        .map_err(db_error)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()
        .map_err(db_error)?;
    settings.bindings.retain(|&g, _| {
        turns
            .values()
            .chain(settings.overrides.values())
            .any(|&v| v == g)
    });
    settings.validate(&turns)?;
    speakers::write_review_links(db, &settings.review_links)?;
    db.execute(
        "UPDATE speaker_settings SET settings=? WHERE id=1",
        [settings.encode()?],
    )
    .map_err(db_error)?;
    if table(db, "speaker_group_undo")? {
        db.execute("DELETE FROM speaker_group_undo", [])
            .map_err(db_error)?;
    }
    Ok(settings.revision)
}
fn adjacent(db: &Connection, first: &TranscriptEntry, second: &TranscriptEntry) -> Result<()> {
    let next: i64 = db
        .query_row(
            "SELECT id FROM transcript WHERE start_seconds>?1 OR (start_seconds=?1 AND id>?2)
        ORDER BY start_seconds,id LIMIT 1",
            params![first.start_seconds, first.id],
            |r| r.get(0),
        )
        .map_err(|_| stale())?;
    if next != second.id
        || source(first) != source(second)
        || second.end_seconds <= first.end_seconds
        || second.start_seconds + 0.025 < first.end_seconds
    {
        return Err(error("只能合并同一音源、时间相邻且没有重叠的两句发言。"));
    }
    Ok(())
}

impl MeetingStore {
    pub fn segment_info(&self) -> Result<SegmentInfo> {
        info(self.inner.lock().db()?)
    }

    pub fn edit_segments_with(
        &self,
        edit: SegmentEdit,
        before: impl FnOnce(&Connection, &[i64]) -> Result<()>,
    ) -> Result<()> {
        let mut inner = self.inner.lock();
        let related = speakers::Related(inner.db_mut()?);
        let tx = rusqlite::Transaction::new_unchecked(
            related.0,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(db_error)?;
        let db = &*tx;
        let meta = metadata_locked(db)?;
        if !edits::enabled(db)?
            || meta.status != "ended"
            || meta.file_progress.as_ref().is_some_and(|p| !p.eof)
        {
            return Err(error("请在会议或文件转写完成后调整分段。"));
        }
        let state = info(db)?;
        let old = Speakers::read(db)?;
        if state.revision != edit.layout
            || old.as_ref().map(|s| s.settings.revision) != edit.speakers
            || edits::position(db, edit.entry_id)?.0 != edit.revision
        {
            return Err(stale());
        }
        initialize(db)?;
        let pos: i64 = db
            .query_row(
                "SELECT pos FROM transcript_order WHERE entry_id=?",
                [edit.entry_id],
                |r| r.get(0),
            )
            .map_err(|_| stale())?;
        let revision = edit.speakers.unwrap_or_default();
        let mut affected = vec![edit.entry_id];
        if matches!(edit.action, SegmentAction::Undo) {
            if state.undo.is_none() || !state.affected.contains(&edit.entry_id) {
                return Err(stale());
            }
            let raw: String = db
                .query_row("SELECT saved FROM transcript_layout", [], |r| r.get(0))
                .map_err(db_error)?;
            let saved: Saved = serde_json::from_str(&raw).map_err(|_| stale())?;
            if saved.ids.is_empty()
                || saved.ids.len() > 2
                || saved.ids.first() != state.affected.first()
            {
                return Err(stale());
            }
            affected = state.affected;
            let prev = edits::position(db, affected[0])?.0;
            remove_rows(db, &affected)?;
            shift(
                db,
                saved.position,
                saved.ids.len() as i64 - affected.len() as i64,
            )?;
            restore(db, &saved)?;
            for (i, &id) in saved.ids.iter().enumerate() {
                place(db, saved.position + i as i64, id)?;
            }
            let restored = entries_locked(db, saved.position - 1, saved.position)?
                .pop()
                .ok_or_else(stale)?;
            mark(db, &restored, prev)?;
            if let Some(settings) = saved.settings {
                save_speakers(db, settings, revision)?;
            }
            db.execute(
                "UPDATE transcript_layout SET revision=revision+1,action=NULL,saved=NULL",
                [],
            )
            .map_err(db_error)?;
        } else {
            let rows = entries_locked(db, pos - 1, pos + 1)?;
            let first = rows.first().ok_or_else(stale)?;
            let mut left = first.clone();
            let mut settings = old.as_ref().map(|s| s.settings.clone());
            let (action, choice, right) = match edit.action {
                SegmentAction::Split {
                    offset,
                    at,
                    left: who,
                    right,
                } => {
                    let index = edits::byte_offset(&first.text, offset)?;
                    if !at.is_finite()
                        || at - first.start_seconds < 0.05
                        || first.end_seconds - at < 0.05
                        || first.text[..index].trim().is_empty()
                        || first.text[index..].trim().is_empty()
                        || first.text[..index].ends_with('\r')
                            && first.text[index..].starts_with('\n')
                    {
                        return Err(error("请在句中选择拆分位置，并为两句保留足够的录音时间。"));
                    }
                    let id = db
                        .query_row(
                            "UPDATE transcript_layout SET high_id=high_id+1 RETURNING high_id",
                            [],
                            |r| r.get::<_, i64>(0),
                        )
                        .map_err(db_error)?;
                    let key = format!(
                        "{}:cut:{}",
                        first.source_key.split(":cut:").next().unwrap_or(""),
                        Uuid::new_v4().simple()
                    );
                    let tail = TranscriptEntry {
                        id,
                        source_key: key,
                        start_seconds: at,
                        end_seconds: first.end_seconds,
                        text: left.text.split_off(index),
                    };
                    left.end_seconds = at;
                    ("split", who, Some((tail, right)))
                }
                SegmentAction::Merge {
                    next,
                    next_revision,
                    speaker,
                } => {
                    let second = rows.get(1).filter(|e| e.id == next).ok_or_else(stale)?;
                    if edits::position(db, next)?.0 != next_revision {
                        return Err(stale());
                    }
                    adjacent(db, first, second)?;
                    if let Some(s) = old.as_ref()
                        && s.sources.get(&first.id) != s.sources.get(&next)
                    {
                        return Err(error("不同音源的发言不能合并。"));
                    }
                    left.end_seconds = second.end_seconds;
                    left.text.push_str(&second.text);
                    affected.push(next);
                    ("merge", speaker, None)
                }
                SegmentAction::Undo => unreachable!(),
            };
            let saved = snapshot(db, pos, affected.clone(), &old)?;
            let encoded = serde_json::to_string(&saved).map_err(|_| stale())?;
            remove_rows(db, &affected)?;
            shift(db, pos, if right.is_some() { 1 } else { -1 })?;
            add_row(db, pos, &left)?;
            mark(db, &left, edit.revision)?;
            if let Some((tail, _)) = &right {
                add_row(db, pos + 1, tail)?;
                mark(db, tail, 0)?;
            }
            let mut next_rev = None;
            if let (Some(s), Some(mut cfg)) = (old.as_ref(), settings.take()) {
                let removed = affected.get(1).copied();
                let mut choice = choice;
                if let Some(next) = removed {
                    cfg.overrides.remove(&next);
                    cfg.review_links.remove(&next);
                    if matches!(choice, SegmentSpeaker::Keep)
                        && cfg.review_links.get(&first.id) == Some(&next)
                    {
                        choice = SegmentSpeaker::Review { anchor: next };
                    }
                }
                // Retarget other rows before deleting or moving their anchor.
                // Do not follow this sentence into its newly selected group.
                let moved = matches!(choice,SegmentSpeaker::Review{anchor} if anchor!=first.id);
                let inherits_second =
                    matches!(choice,SegmentSpeaker::Review{anchor} if Some(anchor)==removed);
                for (&id, anchor) in &mut cfg.review_links {
                    if id == first.id
                        || !(Some(*anchor) == removed || (moved && *anchor == first.id))
                    {
                        continue;
                    }
                    if Some(*anchor) == removed && inherits_second {
                        *anchor = first.id;
                        continue;
                    }
                    let previous = s
                        .labels
                        .get(anchor)
                        .filter(|l| l.reviewed && l.group != 0)
                        .map(|l| l.group)
                        .ok_or_else(stale)?;
                    *anchor = s
                        .turns
                        .keys()
                        .copied()
                        .find(|id| {
                            !affected.contains(id)
                                && s.effective_group(*id) == Some((true, previous))
                                && !s.settings.review_links.contains_key(id)
                        })
                        .ok_or_else(|| {
                            error("其他发言仍引用这两句的分组，请先调整这些发言的归属。")
                        })?;
                }
                assign(
                    db,
                    s,
                    &mut cfg,
                    first,
                    first.id,
                    choice,
                    affected.get(1).copied(),
                )?;
                if let Some((tail, who)) = right.as_ref() {
                    assign(db, s, &mut cfg, first, tail.id, who.clone(), None)?;
                }
                // Restore only the automatic fallback that actually existed for this id.
                // A manually assigned name must never become an automatic match.
                if let Some(row) = saved
                    .rows
                    .get("speaker_automatic")
                    .and_then(|rows| rows.iter().find(|r| r[0].as_i64() == Some(first.id)))
                {
                    db.execute(
                        "INSERT INTO speaker_automatic VALUES(?,?)",
                        params![first.id, row[1].as_str().ok_or_else(stale)?],
                    )
                    .map_err(db_error)?;
                }
                next_rev = Some(save_speakers(db, cfg, revision)?);
            } else if !matches!(choice, SegmentSpeaker::Keep | SegmentSpeaker::Unknown)
                || right
                    .as_ref()
                    .is_some_and(|(_, r)| !matches!(r, SegmentSpeaker::Unknown))
            {
                return Err(error("请先在本场会议启用发言人识别。"));
            }
            let second = right.as_ref().map(|(r, _)| r.id);
            let cursor = metadata_locked(db)?.summary_cursor;
            db.execute("UPDATE transcript_layout SET revision=revision+1,action=?,first_id=?,second_id=?,speaker_revision=?,cursor=?,saved=?",
                params![action,first.id,second,next_rev.map(|x|x as i64),cursor,encoded]).map_err(db_error)?;
        }
        if table(db, "speaker_review_index")? {
            Self::set_review_index(db, None)?;
        }
        before(db, &affected)?;
        tx.commit().map_err(db_error)?;
        drop(related);
        inner.reference_cache = None;
        self.retry_export_locked(&mut inner, super::ALL_EXPORTS);
        Ok(())
    }
}
