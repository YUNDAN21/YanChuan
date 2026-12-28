//! A roster belongs to a single meeting. Only the numbered groups and human
//! choices and optional per-entry device labels persist. There are no acoustic profiles in these tables.
use std::collections::{BTreeMap, HashSet};

use super::{
    ALL_EXPORTS, Connection, MeetingError, MeetingStore, OptionalExtension, Result,
    TranscriptEntry, db_error, params,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeakerEdit {
    pub revision: u64,
    pub participants: Vec<String>,
    pub bindings: BTreeMap<u32, String>,
    /// Display only. Never used as labels for speaker matching or enrollment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub display_names: BTreeMap<String, String>,
    /// Entry-level corrections. Removing a key restores the acoustic label.
    pub overrides: BTreeMap<i64, u32>,
    /// An explicit move to a post-meeting group follows a representative
    /// utterance, not a transient group number that can change on reanalysis.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub review_links: BTreeMap<i64, i64>,
}

/// Capture provenance, independent of any user-edited name or group.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TurnSource {
    Microphone,
    System,
    Mixed,
}

impl TurnSource {
    fn tag(self) -> &'static str {
        match self {
            Self::Microphone => "microphone",
            Self::System => "system",
            Self::Mixed => "mixed",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Microphone => "本机麦克风",
            Self::System => "系统声音",
            Self::Mixed => "两路声音",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speakers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_group_entry: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<i64, VoiceLabel>,
    pub settings: SpeakerEdit,
    /// 0 means undecided. 1..=32 are acoustic, 33..=64 manual groups.
    pub turns: BTreeMap<i64, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<i64, TurnSource>,
    /// Acoustic continuity only. The client also checks the current labels.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub continuations: BTreeMap<i64, i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceLabel {
    pub group: u32,
    pub name: String,
    pub manual: bool,
    /// Only the entry explicitly identified by the user is a teaching example.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reference: bool,
    /// A group rename can teach this voice without making it a single-entry exception.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group_reference: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewed: bool,
    pub suggestion: String,
}

fn has_review_table(db: &Connection) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_review_index')", [], |r| r.get(0)).map_err(db_error)
}

fn invalid(message: &str) -> MeetingError {
    MeetingError::request_failed(message)
}

pub fn validate_participants(names: &[String]) -> Result<()> {
    if names.len() > 64 {
        return Err(invalid("本次名单最多 64 人。"));
    }
    let mut used = HashSet::new();
    for name in names {
        if name.trim() != name
            || name.is_empty()
            || name.chars().count() > 40
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || " .·-_'’()（）".contains(c))
            || !name.chars().any(char::is_alphanumeric)
        {
            return Err(invalid(
                "姓名须为 1 至 40 个字符，可用文字、数字、空格、间隔号、连字符、下划线、撇号和括号。",
            ));
        }
        if !used.insert(name.to_lowercase()) {
            return Err(invalid("参会人姓名重复，请使用不同的称呼。"));
        }
    }
    Ok(())
}

// A caller may attach its companion database in the before-commit hook.
// Always detach after commit or rollback, before reopening the store to readers.
pub(super) struct Related<'a>(pub(super) &'a Connection);
impl Drop for Related<'_> {
    fn drop(&mut self) {
        let _ = self.0.execute_batch("DETACH DATABASE companion");
    }
}

impl SpeakerEdit {
    fn filter_automatic(&self, label: &mut VoiceLabel) {
        if !label.manual && !self.participants.is_empty() {
            for name in [&mut label.name, &mut label.suggestion] {
                if !self.participants.contains(name) {
                    name.clear();
                }
            }
        }
    }

    pub(super) fn validate(&self, turns: &BTreeMap<i64, u32>) -> Result<()> {
        validate_participants(&self.participants)?;
        let automatic = turns.values().copied().collect::<HashSet<_>>();
        for (&id, &anchor) in &self.review_links {
            if id == anchor
                || !turns.contains_key(&id)
                || !turns.contains_key(&anchor)
                || self.overrides.contains_key(&id)
                || self.review_links.contains_key(&anchor)
            {
                return Err(invalid("发言或目标分组无效，请重新打开当前会议。"));
            }
        }
        for (id, group) in &self.overrides {
            if !turns.contains_key(id)
                || (*group != 0 && !automatic.contains(group) && !(33..=64).contains(group))
            {
                return Err(invalid("发言或目标分组无效，请重新打开当前会议。"));
            }
        }
        for (group, name) in &self.bindings {
            if *group == 0
                || (!automatic.contains(group) && !self.overrides.values().any(|g| g == group))
                || !self.participants.contains(name)
            {
                return Err(invalid("请从参会人名单中选择姓名，分配给已有的分组。"));
            }
        }
        Ok(())
    }

    pub(super) fn encode(&self) -> Result<String> {
        // Older clients decode the settings JSON with deny_unknown_fields.
        // Keep optional links in their own table within the same transaction.
        let mut base = self.clone();
        base.review_links.clear();
        base.display_names.clear();
        serde_json::to_string(&base).map_err(|_| invalid("无法保存发言人信息。"))
    }

    fn describe(&self, id: u32, source: Option<TurnSource>) -> String {
        let key = self
            .bindings
            .get(&id)
            .map_or_else(|| format!("group:{id}"), |n| format!("name:{n}"));
        let name = self
            .display_names
            .get(&key)
            .cloned()
            .unwrap_or_else(|| self.label(id));
        match source {
            Some(s) => format!("{} · {name}", s.label()),
            None => name,
        }
    }

    fn label(&self, id: u32) -> String {
        if let Some(name) = self.bindings.get(&id) {
            name.clone()
        } else {
            match id {
                0 => "未区分".to_owned(),
                1..=32 => format!("发言人 {id}"),
                _ => format!("手动分组 {}", id - 32),
            }
        }
    }
}

impl Speakers {
    /// Keep retained (even manually hidden) identities separate from new local cluster IDs.
    /// Recycle numbers when their last row is replaced, independently of the round count.
    pub fn review_groups(
        &self,
        rows: &BTreeMap<i64, VoiceLabel>,
        extra: impl IntoIterator<Item = u32>,
    ) -> Result<BTreeMap<u32, u32>> {
        let mut used: HashSet<_> = self
            .labels
            .iter()
            .filter(|(id, l)| l.reviewed && !rows.contains_key(id))
            .map(|(_, l)| l.group)
            .collect();
        // A reviewed group number is local to one analysis. Do not let an
        // unrelated cluster inherit its name when numbers are recycled.
        used.extend(
            self.settings
                .display_names
                .keys()
                .filter_map(|key| key.strip_prefix("review:")?.parse::<u32>().ok()),
        );
        let mut ids: Vec<_> = rows.values().map(|l| l.group).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut mapped = BTreeMap::new();
        let mut next = 1u32;
        // Allocate groups with persisted entries first. Unaligned candidates never
        // change the mapping used in the store transaction.
        for group in ids.into_iter().chain(extra) {
            if mapped.contains_key(&group) {
                continue;
            }
            let assigned = if group == 0 || (!(33..=64).contains(&group) && used.insert(group)) {
                group
            } else {
                while (33..=64).contains(&next) || !used.insert(next) {
                    next = next
                        .checked_add(1)
                        .ok_or_else(|| invalid("发言人分组数量超出范围"))?;
                }
                next
            };
            mapped.insert(group, assigned);
        }
        Ok(mapped)
    }

    /// Reviewed and original group numbers are independent namespaces.
    /// Explicit moves and roster bindings refer to the original groups.
    pub fn effective_group(&self, id: i64) -> Option<(bool, u32)> {
        let original = *self.turns.get(&id)?;
        if let Some(anchor) = self.settings.review_links.get(&id) {
            let group = self
                .labels
                .get(anchor)
                .filter(|l| l.reviewed)
                .map_or(0, |l| l.group);
            return Some((true, group));
        }
        if let Some(&group) = self.settings.overrides.get(&id) {
            return Some((false, group));
        }
        if !self.settings.bindings.contains_key(&original)
            && let Some(label) = self.labels.get(&id).filter(|l| l.reviewed)
        {
            return Some((true, label.group));
        }
        Some((false, original))
    }

    pub(super) fn read(db: &Connection) -> Result<Option<Self>> {
        let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_settings')",[],|row|row.get(0)).map_err(db_error)?;
        if !exists {
            return Ok(None);
        }
        let mut settings = read_settings(db)?;
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_review_links')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(db_error)? {
            settings.review_links = db
                .prepare("SELECT entry_id, anchor FROM speaker_review_links")
                .map_err(db_error)?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(db_error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_error)?;
        }
        let mut statement = db
            .prepare("SELECT entry_id, speaker FROM speaker_turns ORDER BY entry_id")
            .map_err(db_error)?;
        let turns = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db_error)?
            .collect::<rusqlite::Result<BTreeMap<i64, u32>>>()
            .map_err(db_error)?;
        settings.validate(&turns)?;
        let mut sources = BTreeMap::new();
        let has_sources:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_sources')",[],|row|row.get(0)).map_err(db_error)?;
        if has_sources {
            let mut statement = db
                .prepare("SELECT entry_id, source FROM speaker_sources")
                .map_err(db_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(db_error)?;
            for row in rows {
                let (key, tag) = row.map_err(db_error)?;
                let source = match tag.as_str() {
                    "microphone" => TurnSource::Microphone,
                    "system" => TurnSource::System,
                    "mixed" => TurnSource::Mixed,
                    _ => return Err(invalid("无法读取发言音源。")),
                };
                sources.insert(key, source);
            }
        }
        let mut labels = BTreeMap::new();
        if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_labels')",[],|r|r.get::<_,bool>(0)).map_err(db_error)?{
            let mut st=db.prepare("SELECT entry_id,label FROM speaker_labels").map_err(db_error)?;
            let rows=st.query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).map_err(db_error)?;
            for row in rows {
                let (id, label) = row.map_err(db_error)?;
                let mut label = serde_json::from_str(&label).map_err(|_| invalid("无法读取发言人标注"))?;
                settings.filter_automatic(&mut label);
                labels.insert(id, label);
            }
        }
        let mut continuations = BTreeMap::new();
        if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_continuations')",[],|r|r.get::<_,bool>(0)).map_err(db_error)?{
            continuations=db.prepare("SELECT entry_id,previous FROM speaker_continuations").map_err(db_error)?
                .query_map([],|r|Ok((r.get(0)?,r.get(1)?))).map_err(db_error)?
                .collect::<rusqlite::Result<_>>().map_err(db_error)?;
        }
        let undo_group_entry = if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_group_undo')",
            [], |r| r.get::<_,bool>(0),
        ).map_err(db_error)? {
            db.query_row("SELECT anchor FROM speaker_group_undo WHERE revision=?",
                [settings.revision.to_string()], |r| r.get(0)).optional().map_err(db_error)?
        } else { None };
        Ok(Some(Self {
            undo_group_entry,
            continuations,
            labels,
            settings,
            turns,
            sources,
        }))
    }

    /// Identity is independent of the text displayed in this meeting. Keep
    /// original, reviewed, and named identities in separate namespaces.
    pub fn identity(&self, id: i64) -> Option<String> {
        let (reviewed, group) = self.effective_group(id)?;
        let bound = (!reviewed)
            .then(|| self.settings.bindings.get(&group))
            .flatten();
        let label = self.labels.get(&id).filter(|l| {
            l.manual
                || (bound.is_none()
                    && !self.settings.overrides.contains_key(&id)
                    && !self.settings.review_links.contains_key(&id))
        });
        if let Some(n) = label.map(|l| &l.name).filter(|n| !n.is_empty()).or(bound) {
            return Some(format!("name:{n}"));
        }
        (group != 0).then(|| {
            if reviewed {
                format!("review:{group}")
            } else {
                format!("group:{group}")
            }
        })
    }

    pub(super) fn render(&self, entry: &TranscriptEntry) -> String {
        let Some((reviewed, group)) = self.effective_group(entry.id) else {
            return entry.markdown_with_speaker(None);
        };
        let key = self.identity(entry.id).unwrap_or_default();
        let name = self
            .settings
            .display_names
            .get(&key)
            .cloned()
            .unwrap_or_else(|| {
                if let Some(name) = key.strip_prefix("name:") {
                    name.to_owned()
                } else if reviewed && group != 0 {
                    format!("发言人 {group}")
                } else {
                    self.settings.label(group)
                }
            });
        let shown = self
            .sources
            .get(&entry.id)
            .map_or_else(|| name.clone(), |s| format!("{} · {name}", s.label()));
        entry.markdown_with_speaker(Some(&shown))
    }
}

pub(super) fn write_review_links(db: &Connection, links: &BTreeMap<i64, i64>) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS speaker_review_links(
                    entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),
                    anchor INTEGER NOT NULL REFERENCES speaker_turns(entry_id));
                 DELETE FROM speaker_review_links;",
    )
    .map_err(db_error)?;
    let mut insert = db
        .prepare("INSERT INTO speaker_review_links(entry_id, anchor) VALUES (?, ?)")
        .map_err(db_error)?;
    for (&id, &anchor) in links {
        insert.execute(params![id, anchor]).map_err(db_error)?;
    }
    Ok(())
}

enum GroupChange {
    Assign(i64),
    Merge {
        entry: i64,
        target: i64,
    },
    Undo {
        entry: i64,
        links: Option<BTreeMap<i64, i64>>,
    },
}

type LabelMap = BTreeMap<i64, VoiceLabel>;

// Old undo slots stored just the label map. A merge also needs the
// original per-entry links, including moves predating this operation.
#[derive(Serialize, Deserialize)]
enum GroupUndo {
    Merge {
        labels: LabelMap,
        links: BTreeMap<i64, i64>,
    },
    Assign(LabelMap),
}
fn read_group_undo(db: &Connection, revision: u64, entry: i64) -> Result<GroupUndo> {
    let data: String = db
        .query_row(
            "SELECT previous FROM speaker_group_undo WHERE revision=? AND anchor=?",
            params![revision.to_string(), entry],
            |row| row.get(0),
        )
        .map_err(|_| invalid("没有可撤销的分组操作。"))?;
    serde_json::from_str(&data)
        .or_else(|_| serde_json::from_str(&data).map(GroupUndo::Assign))
        .map_err(|_| invalid("无法恢复上次分组。"))
}

fn write_display_names(db: &Connection, names: &BTreeMap<String, String>) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS speaker_display_names(identity TEXT PRIMARY KEY, name TEXT NOT NULL);
        DELETE FROM speaker_display_names;").map_err(db_error)?;
    let mut insert = db
        .prepare("INSERT INTO speaker_display_names VALUES (?, ?)")
        .map_err(db_error)?;
    for (key, name) in names {
        insert.execute(params![key, name]).map_err(db_error)?;
    }
    Ok(())
}

fn read_settings(db: &Connection) -> Result<SpeakerEdit> {
    let row: Option<String> = db
        .query_row(
            "SELECT settings FROM speaker_settings WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let mut edit: SpeakerEdit = serde_json::from_str(row.as_deref().unwrap_or_default())
        .map_err(|_| invalid("本次发言人信息无法读取。"))?;
    if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='speaker_display_names')", [], |r| r.get::<_,bool>(0)).map_err(db_error)? {
        edit.display_names = db.prepare("SELECT identity, name FROM speaker_display_names").map_err(db_error)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_error)?
            .collect::<rusqlite::Result<_>>().map_err(db_error)?;
    }
    Ok(edit)
}

/// Called inside the transcript transaction, before advancing the durable cursor.
pub(super) fn append(
    db: &Connection,
    entry_id: i64,
    group: u32,
    source: Option<TurnSource>,
) -> Result<String> {
    let settings = read_settings(db)?;
    db.execute(
        "INSERT INTO speaker_turns(entry_id,speaker) VALUES (?,?)",
        params![entry_id, group],
    )
    .map_err(db_error)?;
    if let Some(origin) = source {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS speaker_sources(
            entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),
            source TEXT NOT NULL CHECK(source IN ('microphone','system','mixed')))",
        )
        .map_err(db_error)?;
        db.execute(
            "INSERT INTO speaker_sources(entry_id,source) VALUES(?,?)",
            params![entry_id, origin.tag()],
        )
        .map_err(db_error)?;
    }
    Ok(settings.describe(group, source))
}

impl MeetingStore {
    pub fn update_review_index_with(
        &self,
        before: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<()> {
        let mut inner = self.inner.lock();
        let related = Related(inner.db_mut()?);
        let tx = rusqlite::Transaction::new_unchecked(
            related.0,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(db_error)?;
        before(&tx)?;
        tx.commit().map_err(db_error)
    }

    pub fn has_review_index(&self) -> Result<bool> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        if !has_review_table(db)? {
            return Ok(false);
        }
        db.query_row("SELECT EXISTS (SELECT 1 FROM speaker_review_index WHERE id=1 AND length(data)<=4194304)", [], |r|r.get(0)).map_err(db_error)
    }

    /// A versioned index into the original audio, never audio or voice vectors.
    pub fn review_index(&self) -> Result<Option<String>> {
        Self::read_review_index(self.inner.lock().db()?)
    }

    pub(super) fn read_review_index(db: &Connection) -> Result<Option<String>> {
        if !has_review_table(db)? {
            return Ok(None);
        }
        db.query_row(
            "SELECT data FROM speaker_review_index WHERE id=1 AND length(data)<=4194304",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)
    }

    pub fn set_review_index(db: &Connection, data: Option<&str>) -> Result<()> {
        db.execute_batch("CREATE TABLE IF NOT EXISTS speaker_review_index(id INTEGER PRIMARY KEY CHECK(id=1),data TEXT NOT NULL);
                          DELETE FROM speaker_review_index;").map_err(db_error)?;
        if let Some(data) = data.filter(|s| s.len() <= 4_194_304) {
            db.execute("INSERT INTO speaker_review_index VALUES(1,?)", [data])
                .map_err(db_error)?;
        }
        Ok(())
    }

    pub fn voice_file_source(&self) -> Result<Option<String>> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        if !db.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info('meeting') WHERE name='file_source')",[],|r|r.get::<_,bool>(0)).map_err(db_error)?{return Ok(None)}
        db.query_row("SELECT file_source FROM meeting", [], |r| r.get(0))
            .map_err(db_error)
    }

    /// Called by the background matcher for one confirmed utterance.
    /// A newer manual edit always wins, including in another app instance.
    pub fn save_live_label(&self, revision: u64, id: i64, label: &VoiceLabel) -> Result<bool> {
        if label.manual || label.reference || label.reviewed || label.group > 32 {
            return Err(invalid("无效的实时标注"));
        }
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let settings = read_settings(&tx)?;
        if settings.revision != revision {
            return Ok(false);
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS speaker_automatic(entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),label TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS speaker_labels(entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),label TEXT NOT NULL)").map_err(db_error)?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT label FROM speaker_labels WHERE entry_id=?",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        if let Some(data) = previous
            && serde_json::from_str::<VoiceLabel>(&data)
                .map_err(|_| invalid("标注格式无效"))?
                .manual
        {
            return Ok(false);
        }
        let mut label = label.clone();
        settings.filter_automatic(&mut label);
        let data = serde_json::to_string(&label).map_err(|_| invalid("标注格式无效"))?;
        tx.execute(
            "INSERT OR REPLACE INTO speaker_automatic VALUES(?,?)",
            params![id, data],
        )
        .map_err(db_error)?;
        tx.execute(
            "INSERT OR REPLACE INTO speaker_labels VALUES(?,?)",
            params![id, data],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(true)
    }

    /// Apply one analysis or correction transaction without changing the transcript.
    pub fn save_labels(
        &self,
        revision: u64,
        labels: &BTreeMap<i64, VoiceLabel>,
        manual: bool,
        export: bool,
    ) -> Result<Speakers> {
        self.write_labels(
            revision,
            labels,
            manual,
            export,
            false,
            false,
            None,
            |_, _| Ok(()),
        )
    }

    /// Cache-only analysis cannot make a judgment for absent entries.
    pub fn save_cached_labels(
        &self,
        revision: u64,
        labels: &BTreeMap<i64, VoiceLabel>,
    ) -> Result<Speakers> {
        if labels.is_empty() {
            return Err(invalid("本场会议暂无可识别的发言。"));
        }
        self.write_labels(revision, labels, false, true, true, false, None, |_, _| {
            Ok(())
        })
    }

    /// Return the labels in the undo slot for callers previewing a group edit.
    pub fn group_undo_labels(
        &self,
        revision: u64,
        entry: i64,
    ) -> Result<BTreeMap<i64, VoiceLabel>> {
        match read_group_undo(self.inner.lock().db_mut()?, revision, entry)? {
            GroupUndo::Merge { labels, .. } | GroupUndo::Assign(labels) => Ok(labels),
        }
    }

    /// A single undo slot, invalidated by subsequent user edits or reanalysis.
    pub fn undo_speaker_group_with(
        &self,
        revision: u64,
        entry: i64,
        before: impl FnOnce(&Connection, &Speakers, &LabelMap) -> Result<()>,
    ) -> Result<Speakers> {
        let undo = read_group_undo(self.inner.lock().db_mut()?, revision, entry)?;
        let (labels, links) = match undo {
            GroupUndo::Assign(labels) => (labels, None),
            GroupUndo::Merge { labels, links } => (labels, Some(links)),
        };
        self.write_labels(
            revision,
            &labels,
            true,
            true,
            false,
            false,
            Some(GroupChange::Undo { entry, links }),
            |db, state| before(db, state, &labels),
        )
    }

    pub fn merge_review_groups_with(
        &self,
        revision: u64,
        entry: i64,
        target: i64,
        labels: &LabelMap,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        self.write_labels(
            revision,
            labels,
            true,
            true,
            false,
            false,
            Some(GroupChange::Merge { entry, target }),
            before,
        )
    }

    pub fn save_group_rename_with(
        &self,
        revision: u64,
        entry: i64,
        labels: &BTreeMap<i64, VoiceLabel>,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        self.write_labels(
            revision,
            labels,
            true,
            true,
            false,
            false,
            Some(GroupChange::Assign(entry)),
            before,
        )
    }

    pub fn save_corrections_with(
        &self,
        revision: u64,
        labels: &BTreeMap<i64, VoiceLabel>,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        self.write_labels(revision, labels, true, true, false, false, None, before)
    }

    /// Save only observed turns. The caller exports after releasing its command lock.
    pub fn save_review_with(
        &self,
        revision: u64,
        labels: &BTreeMap<i64, VoiceLabel>,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        if labels.is_empty() {
            return Err(invalid("本场会议暂无可识别的发言。"));
        }
        self.write_labels(revision, labels, false, true, true, true, None, before)
    }

    fn write_labels(
        &self,
        revision: u64,
        labels: &BTreeMap<i64, VoiceLabel>,
        manual: bool,
        export: bool,
        partial: bool,
        defer_export: bool,
        group_change: Option<GroupChange>,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        let mut inner = self.inner.lock();
        let related = Related(inner.db_mut()?);
        let tx = rusqlite::Transaction::new_unchecked(
            related.0,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(db_error)?;
        let snapshot = Speakers::read(&tx)?;
        if snapshot.is_none() {
            if !export || manual {
                return Err(invalid("请先识别本场会议的发言人。"));
            }
            tx.execute_batch("CREATE TABLE speaker_settings(id INTEGER PRIMARY KEY CHECK(id=1), settings TEXT NOT NULL);
              CREATE TABLE speaker_turns(entry_id INTEGER PRIMARY KEY REFERENCES transcript(id), speaker INTEGER NOT NULL CHECK(speaker BETWEEN 0 AND 32));
              INSERT INTO speaker_turns SELECT id,0 FROM transcript;
              CREATE TABLE IF NOT EXISTS speaker_sources(
                 entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),
                 source TEXT NOT NULL CHECK(source IN ('microphone','system','mixed')));
              INSERT INTO speaker_sources SELECT id,CASE WHEN source_key LIKE 'live:mic:%' THEN 'microphone' ELSE 'system' END
                FROM transcript WHERE source_key LIKE 'live:mic:%' OR source_key LIKE 'live:system:%';").map_err(db_error)?;
            tx.execute(
                "INSERT INTO speaker_settings VALUES (1,?)",
                [SpeakerEdit::default().encode()?],
            )
            .map_err(db_error)?;
        }
        let mut state = match snapshot {
            Some(s) => s,
            None => Speakers::read(&tx)?.ok_or_else(|| invalid("缺少发言人信息"))?,
        };
        if state.settings.revision != revision {
            return Err(invalid("名单已更新，请重新打开「名单与分组」。"));
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS speaker_labels(entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id), label TEXT NOT NULL)").map_err(db_error)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS speaker_automatic(entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),label TEXT NOT NULL)").map_err(db_error)?;
        if export && !manual && !partial && state.turns.len() != labels.len() {
            return Err(invalid("会议内容已更新，请重新识别发言人。"));
        }
        if manual || export {
            let (group_anchor, previous_links) = match group_change {
                Some(GroupChange::Assign(entry)) => (Some(entry), None),
                Some(GroupChange::Merge { entry, target }) => {
                    let source = state.effective_group(entry);
                    let dest = state.effective_group(target);
                    if !matches!(source, Some((true, 1..)))
                        || !matches!(dest, Some((true, 1..)))
                        || source == dest
                        || state.settings.review_links.contains_key(&target)
                        || state.turns.keys().any(|&id| {
                            let pinned = state
                                .labels
                                .get(&id)
                                .is_some_and(|l| l.manual && l.reference && !l.group_reference);
                            labels.contains_key(&id)
                                != (state.effective_group(id) == source && !pinned)
                        })
                    {
                        return Err(invalid("分组已更新，请重新选择要合并的发言人。"));
                    }
                    let old = state.settings.review_links.clone();
                    for &id in labels.keys() {
                        state.settings.review_links.insert(id, target);
                    }
                    state.settings.validate(&state.turns)?;
                    write_review_links(&tx, &state.settings.review_links)?;
                    (Some(entry), Some(old))
                }
                Some(GroupChange::Undo { entry, links }) => {
                    if state.undo_group_entry != Some(entry) {
                        return Err(invalid("没有可撤销的分组操作。"));
                    }
                    if let Some(links) = links {
                        state.settings.review_links = links;
                        state.settings.validate(&state.turns)?;
                        write_review_links(&tx, &state.settings.review_links)?;
                    }
                    (None, None)
                }
                None => (None, None),
            };
            if state.undo_group_entry.take().is_some() {
                tx.execute("DELETE FROM speaker_group_undo", [])
                    .map_err(db_error)?;
            }
            if let Some(anchor) = group_anchor {
                if !labels.contains_key(&anchor) {
                    return Err(invalid("找不到本次分组的发言。"));
                }
                // Missing / automatic labels use the latest automatic decision on undo.
                let previous: BTreeMap<_, _> = labels
                    .iter()
                    .map(|(&id, label)| {
                        let old = state
                            .labels
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| VoiceLabel {
                                group: label.group,
                                ..Default::default()
                            });
                        (id, old)
                    })
                    .collect();
                let undo = match previous_links {
                    Some(links) => GroupUndo::Merge {
                        labels: previous,
                        links,
                    },
                    None => GroupUndo::Assign(previous),
                };
                let data = match &undo {
                    GroupUndo::Assign(labels) => serde_json::to_string(labels),
                    _ => serde_json::to_string(&undo),
                }
                .map_err(|_| invalid("无法记录本次分组操作。"))?;
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS speaker_group_undo(
                    id INTEGER PRIMARY KEY CHECK(id=1), revision TEXT NOT NULL,
                    anchor INTEGER NOT NULL, previous TEXT NOT NULL)",
                )
                .map_err(db_error)?;
                tx.execute(
                    "INSERT OR REPLACE INTO speaker_group_undo VALUES(1,?,?,?)",
                    params![(revision + 1).to_string(), anchor, data],
                )
                .map_err(db_error)?;
                state.undo_group_entry = Some(anchor);
            }
        }
        let mut previous_members: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
        if export && !manual && !state.settings.display_names.is_empty() {
            for (&id, l) in &state.labels {
                if l.reviewed && l.group != 0 {
                    previous_members.entry(l.group).or_default().push(id);
                }
            }
        }
        let groups = if export && !manual {
            state.review_groups(labels, [])?
        } else {
            BTreeMap::new()
        };
        for (&id, label) in labels {
            if !state.turns.contains_key(&id)
                || label.group > 64
                    && !(manual
                        && state
                            .labels
                            .get(&id)
                            .is_some_and(|l| l.reviewed && l.group == label.group))
            {
                return Err(invalid("发言不存在"));
            }
            let mut next = label.clone();
            if let Some(&group) = groups.get(&next.group) {
                next.group = group;
            }
            state.settings.filter_automatic(&mut next);
            next.reviewed = if manual {
                state.labels.get(&id).is_some_and(|l| l.reviewed)
            } else {
                export
            };
            if !manual {
                if label.manual || label.reference || label.group_reference {
                    return Err(invalid("无法覆盖手动指定的姓名。"));
                }
                let data = serde_json::to_string(&next).map_err(|_| invalid("标注格式无效"))?;
                tx.execute(
                    "INSERT OR REPLACE INTO speaker_automatic VALUES(?,?)",
                    params![id, data],
                )
                .map_err(db_error)?;
                if let Some(previous) = state.labels.get(&id).filter(|r| r.manual) {
                    next = previous.clone();
                    next.group = groups.get(&label.group).copied().unwrap_or(label.group);
                    next.reviewed = export;
                }
            } else if !label.manual {
                let saved: Option<String> = tx
                    .query_row(
                        "SELECT label FROM speaker_automatic WHERE entry_id=?",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(db_error)?;
                if let Some(data) = saved {
                    next = serde_json::from_str(&data).map_err(|_| invalid("标注格式无效"))?;
                    state.settings.filter_automatic(&mut next);
                } else {
                    tx.execute("DELETE FROM speaker_labels WHERE entry_id=?", [id])
                        .map_err(db_error)?;
                    state.labels.remove(&id);
                    continue;
                }
            }
            {
                let data = serde_json::to_string(&next).map_err(|_| invalid("标注格式无效"))?;
                tx.execute(
                    "INSERT OR REPLACE INTO speaker_labels VALUES(?,?)",
                    params![id, data],
                )
                .map_err(db_error)?;
                state.labels.insert(id, next);
            }
        }
        if export && !manual && !state.settings.display_names.is_empty() {
            // Retain the alias if all reassigned entries stayed together in
            // exactly the same group. Splits and merges have no safe owner.
            let mut by_group: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
            for (&id, l) in &state.labels {
                if l.reviewed && l.group != 0 {
                    by_group.entry(l.group).or_default().push(id);
                }
            }
            let old_names = state.settings.display_names.clone();
            for (group, ids) in previous_members {
                let key = format!("review:{group}");
                if by_group.contains_key(&group) {
                    continue;
                }
                let Some(name) = state.settings.display_names.remove(&key) else {
                    continue;
                };
                if let Some(new_group) = ids
                    .first()
                    .and_then(|i| state.labels.get(i))
                    .map(|l| l.group)
                    && by_group.get(&new_group) == Some(&ids)
                {
                    state
                        .settings
                        .display_names
                        .insert(format!("review:{new_group}"), name);
                }
            }
            if state.settings.display_names != old_names {
                write_display_names(&tx, &state.settings.display_names)?;
            }
        }
        if manual || export {
            state.settings.revision += 1;
            tx.execute(
                "UPDATE speaker_settings SET settings=? WHERE id=1",
                [state.settings.encode()?],
            )
            .map_err(db_error)?;
        }
        if export && !manual && has_review_table(&tx)? {
            Self::set_review_index(&tx, None)?;
        }
        before(&tx, &state)?;
        tx.commit().map_err(db_error)?;
        drop(related);
        if (export || manual) && !defer_export {
            self.retry_export_locked(&mut inner, ALL_EXPORTS);
        }
        Ok(state)
    }
    /// Only the creator of a new recording or file transcription calls this.
    pub fn enable_speakers(&self, participants: Vec<String>) -> Result<()> {
        validate_participants(&participants)?;
        let settings = SpeakerEdit {
            participants,
            ..Default::default()
        };
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        if super::last_entry_locked(&tx)? != 0 {
            return Err(invalid("请在开始转写前勾选「区分发言人」。"));
        }
        tx.execute_batch("CREATE TABLE speaker_settings(id INTEGER PRIMARY KEY CHECK(id=1), settings TEXT NOT NULL);
            CREATE TABLE speaker_turns(entry_id INTEGER PRIMARY KEY REFERENCES transcript(id), speaker INTEGER NOT NULL CHECK(speaker BETWEEN 0 AND 32));").map_err(db_error)?;
        tx.execute(
            "INSERT INTO speaker_settings VALUES(1,?)",
            [settings.encode()?],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)
    }

    pub fn speakers(&self) -> Result<Option<Speakers>> {
        Speakers::read(self.inner.lock().db()?)
    }

    pub fn update_speakers(&self, edit: SpeakerEdit) -> Result<Speakers> {
        self.update_speakers_with(edit, |_, _| Ok(()))
    }

    pub fn update_speakers_with(
        &self,
        edit: SpeakerEdit,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        self.edit_speakers(edit, None, None, before)
    }

    /// Move one entry and release any prior name in the same transaction.
    /// A failed write must never leave the entry temporarily unassigned.
    pub fn move_speaker_with(
        &self,
        revision: u64,
        entry: i64,
        group: Option<u32>,
        anchor: Option<i64>,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        let mut edit = self
            .speakers()?
            .ok_or_else(|| invalid("找不到本场发言人。"))?
            .settings;
        if edit.revision != revision || (group.is_some() && anchor.is_some()) {
            return Err(invalid("发言人信息已更新，请重新选择。"));
        }
        edit.overrides.remove(&entry);
        edit.review_links.remove(&entry);
        if let Some(n) = group {
            edit.overrides.insert(entry, n);
        }
        if let Some(id) = anchor {
            edit.review_links.insert(entry, id);
        }
        let used: HashSet<_> = edit.overrides.values().copied().collect();
        edit.bindings.retain(|n, _| *n <= 32 || used.contains(n));
        self.edit_speakers(edit, Some(entry), None, before)
    }

    pub fn rename_speaker(
        &self,
        revision: u64,
        entry: i64,
        key: &str,
        name: &str,
    ) -> Result<Speakers> {
        validate_participants(&[name.to_owned()])?;
        let edit = self
            .speakers()?
            .ok_or_else(|| invalid("找不到本场发言人。"))?
            .settings;
        if edit.revision != revision {
            return Err(invalid("发言人信息已更新，请重新选择。"));
        }
        self.edit_speakers(edit, None, Some((entry, key, name)), |_, _| Ok(()))
    }

    fn edit_speakers(
        &self,
        mut edit: SpeakerEdit,
        moving: Option<i64>,
        rename: Option<(i64, &str, &str)>,
        before: impl FnOnce(&Connection, &Speakers) -> Result<()>,
    ) -> Result<Speakers> {
        let mut inner = self.inner.lock();
        let related = Related(inner.db_mut()?);
        let tx = rusqlite::Transaction::new_unchecked(
            related.0,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(db_error)?;
        let mut state =
            Speakers::read(&tx)?.ok_or_else(|| invalid("本次录制未启用「区分发言人」。"))?;
        if edit.revision != state.settings.revision {
            return Err(invalid("发言人信息已更新，请重新打开后再编辑。"));
        }
        // Moving a representative must not move any entries that users
        // previously attached to it. Redirect them to another original
        // member of that same review group before validating the edit.
        let mut reanchored = HashSet::new();
        if let Some(entry) = moving
            && edit.review_links.contains_key(&entry)
            && edit.review_links.values().any(|&to| to == entry)
        {
            let group = state.effective_group(entry);
            let replacement = state
                .turns
                .keys()
                .copied()
                .find(|&id| {
                    id != entry
                        && !state.settings.review_links.contains_key(&id)
                        && matches!(group, Some((true, 1..)))
                        && state.effective_group(id) == group
                })
                .ok_or_else(|| invalid("本句是原组唯一的识别依据。请先调整跟随本句分组的发言。"))?;
            for (&id, anchor) in &mut edit.review_links {
                if *anchor == entry {
                    *anchor = replacement;
                    reanchored.insert(id);
                }
            }
        }
        edit.validate(&state.turns)?;
        // Only the dedicated rename action may edit presentation names.
        edit.display_names = state.settings.display_names.clone();
        if let Some((entry, key, name)) = rename {
            if state.identity(entry).as_deref() != Some(key) {
                return Err(invalid("本句的发言人已更新，请重新选择。"));
            }
            let same = |n: &str| n.to_lowercase() == name.to_lowercase();
            let exists = state
                .settings
                .participants
                .iter()
                .chain(state.labels.values().map(|l| &l.name))
                .any(|n| same(n) && key.strip_prefix("name:") != Some(n.as_str()))
                || edit
                    .display_names
                    .iter()
                    .any(|(id, n)| id != key && same(n));
            if exists {
                return Err(invalid(
                    "本场已有同名发言人。要更改本句归属，请直接选择该发言人。",
                ));
            }
            if key.strip_prefix("name:") == Some(name) {
                edit.display_names.remove(key);
            } else {
                edit.display_names.insert(key.to_owned(), name.to_owned());
            }
        }
        if let Some(id) = moving {
            if !state.turns.contains_key(&id) {
                return Err(invalid("发言不存在。"));
            }
            if state.labels.get(&id).is_some_and(|l| l.manual) {
                // Manual labels always have an automatic table, even when empty.
                let saved: Option<String> = tx
                    .query_row(
                        "SELECT label FROM speaker_automatic WHERE entry_id=?",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(db_error)?;
                if let Some(data) = saved {
                    let mut label: VoiceLabel =
                        serde_json::from_str(&data).map_err(|_| invalid("标注格式无效"))?;
                    edit.filter_automatic(&mut label);
                    let encoded =
                        serde_json::to_string(&label).map_err(|_| invalid("标注格式无效"))?;
                    tx.execute(
                        "UPDATE speaker_labels SET label=? WHERE entry_id=?",
                        params![encoded, id],
                    )
                    .map_err(db_error)?;
                    state.labels.insert(id, label);
                } else {
                    tx.execute("DELETE FROM speaker_labels WHERE entry_id=?", [id])
                        .map_err(db_error)?;
                    state.labels.remove(&id);
                }
            }
        }
        // A freed manual number must not give its old name to a new speaker.
        edit.display_names.retain(|k, _| {
            k.strip_prefix("group:")
                .and_then(|s| s.parse::<u32>().ok())
                .is_none_or(|n| n <= 32 || edit.overrides.values().any(|&x| x == n))
        });
        if edit.display_names != state.settings.display_names {
            write_display_names(&tx, &edit.display_names)?;
        }
        for (&id, &anchor) in &edit.review_links {
            if state.settings.review_links.get(&id) != Some(&anchor)
                && (!matches!(state.effective_group(anchor), Some((true, 1..)))
                    || edit.overrides.contains_key(&anchor)
                    || edit.bindings.contains_key(&state.turns[&anchor]))
            {
                return Err(invalid("目标分组已变更，请重新选择发言人。"));
            }
        }
        let mut available = HashSet::new();
        let mut protected = HashSet::new();
        for (&id, &original) in &state.turns {
            let group = edit.overrides.get(&id).copied().unwrap_or(original);
            if let Some(label) = state.labels.get(&id).filter(|l| l.manual) {
                if edit.overrides.get(&id) != state.settings.overrides.get(&id)
                    || (!reanchored.contains(&id)
                        && edit.review_links.get(&id) != state.settings.review_links.get(&id))
                {
                    return Err(invalid(
                        "本句已手动指定姓名。请先恢复自动识别，再调整分组。",
                    ));
                }
                if edit.bindings.get(&group).is_some_and(|n| n != &label.name)
                    && edit.bindings.get(&group) != state.settings.bindings.get(&group)
                {
                    protected.insert(group);
                }
            } else {
                available.insert(group);
            }
        }
        if !protected.is_subset(&available) {
            return Err(invalid(
                "本组发言均已手动指定姓名。请先恢复自动识别，再为整组指定姓名。",
            ));
        }
        if !edit.participants.is_empty() && edit.participants != state.settings.participants {
            for table in ["speaker_labels", "speaker_automatic"] {
                if !tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                        [table],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(db_error)?
                {
                    continue;
                }
                let mut stmt = tx
                    .prepare(&format!("SELECT entry_id,label FROM {table}"))
                    .map_err(db_error)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                    .map_err(db_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(db_error)?;
                let mut write = tx
                    .prepare(&format!("UPDATE {table} SET label=? WHERE entry_id=?"))
                    .map_err(db_error)?;
                for (id, data) in rows {
                    let mut label: VoiceLabel =
                        serde_json::from_str(&data).map_err(|_| invalid("标注格式无效"))?;
                    let before = label.clone();
                    edit.filter_automatic(&mut label);
                    if label != before {
                        write
                            .execute(params![
                                serde_json::to_string(&label)
                                    .map_err(|_| invalid("标注格式无效"))?,
                                id
                            ])
                            .map_err(db_error)?;
                    }
                }
            }
            for label in state.labels.values_mut() {
                edit.filter_automatic(label);
            }
        }
        edit.revision = edit
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("无法更新本次名单。"))?;
        if edit.review_links != state.settings.review_links {
            write_review_links(&tx, &edit.review_links)?;
        }
        tx.execute(
            "UPDATE speaker_settings SET settings=? WHERE id=1",
            [edit.encode()?],
        )
        .map_err(db_error)?;
        if state.undo_group_entry.take().is_some() {
            tx.execute("DELETE FROM speaker_group_undo", [])
                .map_err(db_error)?;
        }
        state.settings = edit;
        before(&tx, &state)?;
        tx.commit().map_err(db_error)?;
        drop(related);
        self.retry_export_locked(&mut inner, ALL_EXPORTS);
        Ok(state)
    }
}
