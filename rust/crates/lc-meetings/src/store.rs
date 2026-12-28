use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lc_pycompat::{JsonOptions, json_dumps, strip};
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{MeetingError, Result};

mod segments;
pub use segments::{SegmentAction, SegmentEdit, SegmentInfo, SegmentSpeaker};
mod edits;
pub use edits::{EditAction, EditState, EditedText, TextEdit, TextReview};

mod speakers;
pub use speakers::{SpeakerEdit, Speakers, TurnSource, VoiceLabel, validate_participants};

pub const EXPORT_ERROR: &str =
    "会议内容已保存，导出文件写入失败；请检查目录权限或磁盘空间后重试导出。";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileProgress {
    pub processed_ms: i64,
    pub total_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_chunks: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub eof: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingMetadata {
    pub id: String,
    pub title: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub status: String,
    pub summary_cursor: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_progress: Option<FileProgress>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub id: i64,
    pub source_key: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
}

#[derive(Clone, Serialize)]
pub struct TextCorrection {
    pub start_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unprompted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    pub original: String,
    pub text: String,
}

/// The original is the recognizer output before explicit spelling corrections.
#[derive(Clone, Copy)]
pub struct RecognizedText<'a> {
    pub text: &'a str,
    pub original: Option<&'a str>,
    pub speaker: Option<u32>,
}

/// The conditional first pass stays in the local review, never in exports.
pub struct RecognitionTrace<'a> {
    result: RecognizedText<'a>,
    unprompted: Option<&'a str>,
    suggestion: Option<&'a str>,
    source: Option<TurnSource>,
}

impl<'a> RecognizedText<'a> {
    pub fn with_first_pass(self, unprompted: Option<&'a str>) -> RecognitionTrace<'a> {
        RecognitionTrace {
            result: self,
            unprompted,
            suggestion: None,
            source: None,
        }
    }
}

impl<'a> RecognitionTrace<'a> {
    pub fn with_source(mut self, value: Option<TurnSource>) -> Self {
        self.source = value;
        self
    }

    pub fn with_suggestion(mut self, value: Option<&'a str>) -> Self {
        self.suggestion = value;
        self
    }
}

fn has_suggestions(db: &Connection) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transcript_suggestion')",[],|row|row.get(0)).map_err(db_error)
}

impl<'a> From<RecognizedText<'a>> for RecognitionTrace<'a> {
    fn from(result: RecognizedText<'a>) -> Self {
        result.with_first_pass(None)
    }
}

fn has_first_pass(db: &Connection) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transcript_first_pass')",
        [], |row| row.get(0)
    ).map_err(db_error)
}

impl TranscriptEntry {
    pub fn markdown(&self) -> String {
        self.markdown_with_speaker(None)
    }

    fn markdown_with_speaker(&self, label: Option<&str>) -> String {
        let prefix = label.map(|name| format!("{name}：")).unwrap_or_default();
        format!(
            "[{}–{}] {prefix}{}",
            timestamp(self.start_seconds),
            timestamp(self.end_seconds),
            self.text
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingSummary {
    pub id: i64,
    pub first_entry: i64,
    pub last_entry: i64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
    pub model: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryErrorEntry {
    pub id: i64,
    pub message: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingListItem {
    pub id: String,
    pub title: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub status: String,
    pub summary_cursor: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_progress: Option<FileProgress>,
    #[serde(serialize_with = "crate::path::serialize")]
    pub directory: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingContextSnapshot {
    pub meeting_id: String,
    pub through_entry: i64,
    pub content: String,
}

pub fn utc_now() -> String {
    use chrono::Timelike;

    let now = chrono::Utc::now();
    let micros = now.timestamp_subsec_micros().min(999_999);
    let seconds = format!("{}{:02}", now.format("%Y-%m-%dT%H:%M:"), now.second());
    if micros == 0 {
        format!("{seconds}+00:00")
    } else {
        format!("{seconds}.{micros:06}+00:00")
    }
}

pub fn timestamp(seconds: f64) -> String {
    if seconds >= u64::MAX as f64 && seconds.is_finite() {
        // Beyond u64, an f64 already has no fractional part. Divide its exact
        // decimal representation so Python's unbounded hours do not saturate.
        let mut hours = String::new();
        let mut remainder = 0;
        for digit in format!("{seconds:.0}").bytes() {
            remainder = remainder * 10 + u32::from(digit - b'0');
            let quotient = remainder / 3600;
            remainder %= 3600;
            if quotient != 0 || !hours.is_empty() {
                hours.push(char::from(b'0' + quotient as u8));
            }
        }
        return format!("{hours}:{:02}:{:02}", remainder / 60, remainder % 60);
    }
    let seconds = seconds.max(0.0) as u64;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// A serialized handle to a single meeting's database and exports.
pub struct MeetingStore {
    directory: PathBuf,
    inner: Mutex<Inner>,
}

struct Inner {
    db: Option<Connection>,
    export_error: String,
    reference_version: i64,
    reference_cache: Option<std::sync::Arc<crate::meeting_reference::MeetingReference>>,
}

const DATABASE: &str = "meeting.sqlite3";
const SCHEMA: &str = "
            CREATE TABLE meeting(id TEXT PRIMARY KEY, title TEXT, started_at TEXT,
                                 ended_at TEXT, status TEXT, summary_cursor INTEGER DEFAULT 0);
            CREATE TABLE transcript(id INTEGER PRIMARY KEY, source_key TEXT UNIQUE,
                                    start_seconds REAL, end_seconds REAL, text TEXT);
            CREATE TABLE summary(id INTEGER PRIMARY KEY, first_entry INTEGER,
                last_entry INTEGER UNIQUE, start_seconds REAL, end_seconds REAL,
                text TEXT, model TEXT, created_at TEXT);
            CREATE TABLE summary_error(id INTEGER PRIMARY KEY, message TEXT, created_at TEXT);
        ";

const ENTRIES: &str = "SELECT id,source_key,start_seconds,end_seconds,text \
    FROM transcript WHERE id>? AND id<=? ORDER BY id";
const SUMMARIES: &str = "SELECT id,first_entry,last_entry,start_seconds,end_seconds,text,model,created_at \
    FROM summary";
const ALL_EXPORTS: &[&str] = &["transcript.md", "summaries.md", "meeting.json"];
const SUMMARY_EXPORTS: &[&str] = &["summaries.md", "meeting.json"];

impl Inner {
    fn db(&self) -> Result<&Connection> {
        self.db.as_ref().ok_or_else(closed)
    }

    fn db_mut(&mut self) -> Result<&mut Connection> {
        self.db.as_mut().ok_or_else(closed)
    }
}

fn invalid_cursor() -> MeetingError {
    MeetingError::request_failed("文件断点或正文已变化，请重新打开会议。无法确认时请从头导入。")
}

fn closed() -> MeetingError {
    MeetingError::request_failed("Cannot operate on a closed database.")
}

pub(crate) fn db_error(error: rusqlite::Error) -> MeetingError {
    if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
        return MeetingError::request_failed("会议记录无效");
    }
    match error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => MeetingError::request_failed(message),
        other => MeetingError::request_failed(other.to_string()),
    }
}

fn io_error(error: std::io::Error) -> MeetingError {
    MeetingError::request_failed(error.to_string())
}

pub(crate) fn read_database(directory: &Path) -> Result<Connection> {
    let path = directory.join(DATABASE);
    let open = |flags| {
        let db = Connection::open_with_flags(&path, flags)?;
        db.busy_timeout(Duration::from_millis(25))?;
        Ok::<_, rusqlite::Error>(db)
    };
    let probe = |db: Connection| {
        db.query_row("PRAGMA schema_version", [], |_| Ok(()))?;
        Ok::<_, rusqlite::Error>(db)
    };
    // An interrupted writer can leave a WAL requiring a writable connection
    // before even a read-only metadata query can run. Never create a database.
    let db = match open(OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(probe) {
        Err(rusqlite::Error::SqliteFailure(code, _))
            if matches!(
                code.extended_code,
                rusqlite::ffi::SQLITE_READONLY_RECOVERY | rusqlite::ffi::SQLITE_READONLY_CANTINIT
            ) =>
        {
            crate::deletion::reject_link(&path)?;
            let db = open(OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(db_error)?;
            db.execute_batch("PRAGMA query_only=ON;")
                .map_err(db_error)?;
            probe(db).map_err(db_error)?
        }
        result => result.map_err(db_error)?,
    };
    db.busy_timeout(Duration::from_secs(5)).map_err(db_error)?;
    Ok(db)
}

/// A finalized window is persisted in one transaction, even when it contains
/// several voices. No existing transcript ID or summary cursor is moved.
pub struct LiveTurn<'a> {
    pub start: f64,
    pub end: f64,
    pub trace: RecognitionTrace<'a>,
    pub continued: bool,
}

impl MeetingStore {
    pub fn append_live_turns(
        &self,
        key: &str,
        parts: Vec<LiveTurn<'_>>,
    ) -> Result<Vec<TranscriptEntry>> {
        let invalid = || MeetingError::request_failed("发言时间或分段无效。");
        if parts.is_empty()
            || parts.windows(2).any(|w| w[0].end != w[1].start)
            || parts.iter().any(|p| {
                !p.start.is_finite()
                    || !p.end.is_finite()
                    || p.start < 0.
                    || p.end <= p.start
                    || strip(p.trace.result.text).is_empty()
                    || p.trace.result.speaker.is_none()
            })
        {
            return Err(invalid());
        }
        let mut inner = self.inner.lock();
        let export_guard = crate::ownership::acquire(&self.directory.join(".lc-export.lock"));
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let mut entries = Vec::with_capacity(parts.len());
        let mut markdown = String::new();
        for (i, part) in parts.into_iter().enumerate() {
            let source_key = if i == 0 {
                key.to_owned()
            } else {
                format!("{key}:part:{i}")
            };
            let text = part.trace.result.text;
            let (inserted, id, label) =
                Self::insert_recognition(&tx, &source_key, part.start, part.end, text, part.trace)?;
            if !inserted {
                // A replay must not append extra parts after an existing key.
                if i == 0 {
                    return Ok(vec![]);
                }
                return Err(invalid());
            }
            if part.continued && id > 1 {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS speaker_continuations(
                    entry_id INTEGER PRIMARY KEY REFERENCES speaker_turns(entry_id),
                    previous INTEGER NOT NULL REFERENCES speaker_turns(entry_id))",
                )
                .map_err(db_error)?;
                tx.execute(
                    "INSERT INTO speaker_continuations(entry_id,previous) VALUES(?,?)",
                    params![id, id - 1],
                )
                .map_err(db_error)?;
            }
            let entry = TranscriptEntry {
                id,
                source_key,
                start_seconds: part.start,
                end_seconds: part.end,
                text: text.to_owned(),
            };
            markdown.push_str(&format!(
                "\n{}\n",
                entry.markdown_with_speaker(label.as_deref())
            ));
            entries.push(entry);
        }
        tx.commit().map_err(db_error)?;
        if export_guard.is_err() {
            inner.export_error = EXPORT_ERROR.into();
        } else if !inner.export_error.is_empty() || entries[0].id == 1 {
            drop(export_guard);
            let targets = if inner.export_error.is_empty() {
                &["transcript.md"][..]
            } else {
                ALL_EXPORTS
            };
            self.retry_export_locked(&mut inner, targets);
        } else if append_text(&self.directory.join("transcript.md"), &markdown).is_err() {
            inner.export_error = EXPORT_ERROR.into();
        }
        Ok(entries)
    }

    fn insert_recognition(
        tx: &Connection,
        source_key: &str,
        start_seconds: f64,
        end_seconds: f64,
        text: &str,
        trace: RecognitionTrace<'_>,
    ) -> Result<(bool, i64, Option<String>)> {
        let RecognizedText {
            original, speaker, ..
        } = trace.result;
        if segments::enabled(tx)? {
            return Err(MeetingError::request_failed(
                "会议已手动调整分段，不能继续追加转写。",
            ));
        }
        let inserted = tx
            .execute(
                "INSERT INTO transcript(source_key,start_seconds,end_seconds,text)
             SELECT ?,?,?,? WHERE NOT EXISTS (SELECT 1 FROM transcript WHERE source_key=?)",
                params![source_key, start_seconds, end_seconds, text, source_key],
            )
            .map_err(db_error)?;
        let id = tx.last_insert_rowid();
        let raw = original.unwrap_or(text);
        let first = trace
            .unprompted
            .filter(|v| !v.trim().is_empty() && *v != raw);
        if inserted != 0 && (raw != text || first.is_some() || trace.suggestion.is_some()) {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS transcript_original(
                entry_id INTEGER PRIMARY KEY REFERENCES transcript(id), original TEXT NOT NULL)",
            )
            .map_err(db_error)?;
            tx.execute(
                "INSERT INTO transcript_original(entry_id,original) VALUES (?,?)",
                params![id, raw],
            )
            .map_err(db_error)?;
            if let Some(proposed) = trace.suggestion {
                tx.execute_batch("CREATE TABLE IF NOT EXISTS transcript_suggestion(
                    entry_id INTEGER PRIMARY KEY REFERENCES transcript_original(entry_id), text TEXT NOT NULL)").map_err(db_error)?;
                tx.execute(
                    "INSERT INTO transcript_suggestion(entry_id,text) VALUES (?,?)",
                    params![id, proposed],
                )
                .map_err(db_error)?;
            }
            if let Some(first) = first {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS transcript_first_pass(
                    entry_id INTEGER PRIMARY KEY REFERENCES transcript_original(entry_id), text TEXT NOT NULL)"
                ).map_err(db_error)?;
                tx.execute(
                    "INSERT INTO transcript_first_pass(entry_id,text) VALUES (?,?)",
                    params![id, first],
                )
                .map_err(db_error)?;
            }
        }
        let label = speaker
            .filter(|_| inserted != 0)
            .map(|number| speakers::append(tx, id, number, trace.source))
            .transpose()?;
        Ok((inserted != 0, id, label))
    }
}

impl MeetingStore {
    pub fn reference_snapshot(
        &self,
    ) -> Result<std::sync::Arc<crate::meeting_reference::MeetingReference>> {
        let mut inner = self.inner.lock();
        let snapshot = inner.db()?.unchecked_transaction().map_err(db_error)?;
        let db = &snapshot;
        let version: i64 = db
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(db_error)?;
        let metadata = metadata_locked(db)?;
        let last = last_entry_locked(db)?;
        if let Some(cache) = &inner.reference_cache
            && inner.reference_version == version
            && cache.meeting_id == metadata.id
            && cache.through_entry <= last
        {
            if cache.title == metadata.title && cache.through_entry == last {
                return Ok(cache.clone());
            }
            let tail = entries_locked(db, cache.through_entry, last)?;
            drop(snapshot);
            // In-flight questions own immutable Arcs. Only copy the prefix when it is still shared.
            let cache = inner.reference_cache.as_mut().unwrap();
            let reference = std::sync::Arc::make_mut(cache);
            reference.title = metadata.title;
            reference.extend(&tail);
            return Ok(cache.clone());
        }
        let entries = entries_locked(db, 0, last)?;
        let mut reference = crate::meeting_reference::MeetingReference::new(
            &metadata.id,
            &metadata.title,
            &entries,
        );
        reference.through_entry = last;
        let reference = std::sync::Arc::new(reference);
        drop(snapshot);
        inner.reference_version = version;
        inner.reference_cache = Some(reference.clone());
        Ok(reference)
    }

    pub fn open(directory: &Path) -> Result<Self> {
        Self::connect(directory, OpenFlags::SQLITE_OPEN_READ_WRITE)
    }

    fn connect(directory: &Path, flags: OpenFlags) -> Result<Self> {
        let db = Connection::open_with_flags(directory.join(DATABASE), flags).map_err(db_error)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(db_error)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
            .map_err(db_error)?;
        Ok(Self {
            directory: directory.to_owned(),
            inner: Mutex::new(Inner {
                db: Some(db),
                export_error: String::new(),
                reference_version: -1,
                reference_cache: None,
            }),
        })
    }

    pub fn create(root: &Path, title: &str) -> Result<Self> {
        Self::create_session(root, title, false, false)
    }

    pub fn create_file(root: &Path, title: &str) -> Result<Self> {
        Self::create_session(root, title, true, false)
    }

    /// Opt in only while creating a new desktop recording or file transcript.
    /// Opening an existing database never enables or migrates this capability.
    pub fn create_with_edits(root: &Path, title: &str, file: bool) -> Result<Self> {
        Self::create_session(root, title, file, true)
    }

    fn create_session(root: &Path, title: &str, file: bool, editable: bool) -> Result<Self> {
        let id = Uuid::new_v4().simple().to_string();
        let directory = root.join(format!(
            "{}-{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
            &id[..8]
        ));
        fs::create_dir_all(root).map_err(io_error)?;
        fs::create_dir(&directory).map_err(io_error)?;
        let store = Self::connect(
            &directory,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        {
            let mut inner = store.inner.lock();
            let db = inner.db_mut()?;
            db.execute_batch(SCHEMA).map_err(db_error)?;
            let tx = db.transaction().map_err(db_error)?;
            if editable {
                tx.execute_batch(edits::SCHEMA).map_err(db_error)?;
            }
            if file {
                tx.execute_batch(
                    "ALTER TABLE meeting ADD COLUMN file_processed_ms INTEGER NOT NULL DEFAULT 0;
                     ALTER TABLE meeting ADD COLUMN file_total_ms INTEGER;
                     ALTER TABLE meeting ADD COLUMN file_source TEXT;
                     ALTER TABLE meeting ADD COLUMN file_chunks INTEGER;
                     ALTER TABLE meeting ADD COLUMN file_position INTEGER;
                     ALTER TABLE meeting ADD COLUMN file_entries INTEGER;
                     ALTER TABLE meeting ADD COLUMN file_eof INTEGER NOT NULL DEFAULT 0;",
                )
                .map_err(db_error)?;
            }
            let title = strip(title);
            let title = if title.is_empty() {
                "未命名会议"
            } else {
                title
            };
            tx.execute(
                "INSERT INTO meeting(id,title,started_at,status) VALUES(?,?,?,?)",
                params![
                    Uuid::new_v4().simple().to_string(),
                    title,
                    utc_now(),
                    "preparing"
                ],
            )
            .map_err(db_error)?;
            tx.commit().map_err(db_error)?;
        }
        store.export()?;
        Ok(store)
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn export_error(&self) -> String {
        self.inner.lock().export_error.clone()
    }

    pub fn metadata(&self) -> Result<MeetingMetadata> {
        metadata_locked(self.inner.lock().db()?)
    }

    pub fn last_entry(&self) -> Result<i64> {
        last_entry_locked(self.inner.lock().db()?)
    }

    pub fn append(
        &self,
        source_key: &str,
        start_seconds: f64,
        end_seconds: f64,
        text: &str,
    ) -> Result<Option<TranscriptEntry>> {
        self.append_recognition(
            source_key,
            start_seconds,
            end_seconds,
            RecognizedText {
                text,
                original: None,
                speaker: None,
            },
            None,
        )
    }

    pub fn append_recognition<'a>(
        &self,
        source_key: &str,
        start_seconds: f64,
        end_seconds: f64,
        text: impl Into<RecognitionTrace<'a>>,
        processed_ms: Option<i64>,
    ) -> Result<Option<TranscriptEntry>> {
        self.append_chunk(
            source_key,
            start_seconds,
            end_seconds,
            text.into(),
            processed_ms,
            None,
        )
    }

    /// The private source descriptor stays in SQLite, never in meeting exports.
    pub fn bind_file(&self, source: &str, total_ms: Option<i64>) -> Result<()> {
        let n=self.inner.lock().db()?.execute(
            "UPDATE meeting SET file_source=?, file_total_ms=?, file_chunks=0, file_position=0, file_entries=0
             WHERE file_source IS NULL AND file_processed_ms=0 AND NOT EXISTS(SELECT 1 FROM transcript)",
            params![source,total_ms]).map_err(db_error)?;
        if n != 1 {
            return Err(invalid_cursor());
        }
        Ok(())
    }

    /// Pin the decoder and actual PCM duration together, before the first commit.
    pub fn bind_decoded_file(&self, previous: &str, source: &str, total_ms: i64) -> Result<()> {
        let n = self
            .inner
            .lock()
            .db()?
            .execute(
                "UPDATE meeting SET file_source=?, file_total_ms=?
             WHERE file_source=? AND file_total_ms IS NULL AND file_chunks=0
             AND file_processed_ms=0 AND file_eof=0 AND NOT EXISTS(SELECT 1 FROM transcript)",
                params![source, total_ms, previous],
            )
            .map_err(db_error)?;
        if n != 1 {
            return Err(invalid_cursor());
        }
        Ok(())
    }

    pub fn file_cursor(&self, expected: i64) -> Result<(String, f64, Option<i64>)> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        let (source, bits, ms, total): (String, i64, i64, Option<i64>) = db
            .query_row(
                "SELECT file_source,file_position,file_processed_ms,file_total_ms FROM meeting
             WHERE file_chunks=? AND file_eof=0 AND file_entries=(SELECT COUNT(*) FROM transcript)
             AND file_entries=(SELECT COALESCE(MAX(id),0) FROM transcript)
             AND status IN ('stopped','cancelled','error','interrupted')",
                [expected],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|_| invalid_cursor())?;
        let end = f64::from_bits(bits as u64);
        if expected < 0
            || !end.is_finite()
            || end < 0.0
            || (end == 0.0) != (expected == 0)
            || (end * 1000.).round() as i64 != ms
            || total.map_or(expected != 0, |total| ms >= total)
        {
            return Err(invalid_cursor());
        }
        Ok((source, end, total))
    }

    pub fn begin_resume(&self, expected: i64, source: &str) -> Result<()> {
        let n=self.inner.lock().db()?.execute(
            "UPDATE meeting SET status='preparing', ended_at=NULL, file_source=? WHERE file_chunks=? AND file_eof=0
             AND status IN ('stopped','cancelled','error','interrupted')", params![source,expected]).map_err(db_error)?;
        if n != 1 {
            return Err(invalid_cursor());
        }
        Ok(())
    }

    pub fn commit_file_window(
        &self,
        index: u64,
        start: f64,
        end: f64,
        text: &str,
        position: f64,
        eof: bool,
    ) -> Result<Option<TranscriptEntry>> {
        self.commit_recognition_window(
            index,
            start,
            end,
            RecognizedText {
                text,
                original: None,
                speaker: None,
            },
            position,
            eof,
        )
    }

    pub fn commit_recognition_window<'a>(
        &self,
        index: u64,
        start: f64,
        end: f64,
        text: impl Into<RecognitionTrace<'a>>,
        position: f64,
        eof: bool,
    ) -> Result<Option<TranscriptEntry>> {
        if !position.is_finite() || position <= 0. || (position - end).abs() > 0.000051 {
            return Err(invalid_cursor());
        }
        self.append_chunk(
            &format!("file:{index}"),
            start,
            end,
            text.into(),
            Some((position * 1000.).round() as i64),
            Some((index, position, eof)),
        )
    }

    pub fn set_file_duration(&self, total_ms: i64) -> Result<()> {
        self.inner
            .lock()
            .db()?
            .execute("UPDATE meeting SET file_total_ms=?", [total_ms])
            .map_err(db_error)?;
        Ok(())
    }

    pub fn append_file_chunk(
        &self,
        source_key: &str,
        start_seconds: f64,
        end_seconds: f64,
        text: &str,
        processed_ms: i64,
    ) -> Result<Option<TranscriptEntry>> {
        self.append_chunk(
            source_key,
            start_seconds,
            end_seconds,
            RecognizedText {
                text,
                original: None,
                speaker: None,
            }
            .into(),
            Some(processed_ms),
            None,
        )
    }

    fn append_chunk(
        &self,
        source_key: &str,
        start_seconds: f64,
        end_seconds: f64,
        trace: RecognitionTrace<'_>,
        processed_ms: Option<i64>,
        window: Option<(u64, f64, bool)>,
    ) -> Result<Option<TranscriptEntry>> {
        let text = trace.result.text;
        if !start_seconds.is_finite()
            || !end_seconds.is_finite()
            || start_seconds < 0.0
            || end_seconds < start_seconds
        {
            return Err(MeetingError::request_failed("转写时间范围无效"));
        }
        let text = strip(text);
        if text.is_empty() && processed_ms.is_none() {
            return Ok(None);
        }
        let mut inner = self.inner.lock();
        // No export may include the committed row before its incremental append.
        let export_guard = crate::ownership::acquire(&self.directory.join(".lc-export.lock"));
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        // The checkpoint and its transcript must become durable together.
        // Silent windows advance the checkpoint without adding a blank row.
        if let Some(processed) = processed_ms {
            if let Some((index, end, eof)) = window {
                let n=tx.execute(
                    "UPDATE meeting SET file_processed_ms=?, file_chunks=file_chunks+1, file_position=?,
                     file_eof=?, file_entries=file_entries+?
                     WHERE file_chunks=? AND file_eof=0 AND file_processed_ms<? AND file_total_ms>=?
                     AND (file_total_ms=?)=? AND ABS(file_processed_ms-?)<=1",
                    params![processed,end.to_bits() as i64,eof,!text.is_empty(),i64::try_from(index).map_err(|_|invalid_cursor())?,processed,processed,processed,eof,
                        (start_seconds*1000.).round() as i64]).map_err(db_error)?;
                if n != 1 {
                    return Err(invalid_cursor());
                }
            } else {
                tx.execute(
                    "UPDATE meeting SET file_processed_ms=MAX(file_processed_ms,?)",
                    [processed],
                )
                .map_err(db_error)?;
            }
            if text.is_empty() {
                tx.commit().map_err(db_error)?;
                return Ok(None);
            }
        }
        let (inserted, id, label) =
            Self::insert_recognition(&tx, source_key, start_seconds, end_seconds, text, trace)?;
        if !inserted && window.is_some() {
            return Err(invalid_cursor());
        }
        tx.commit().map_err(db_error)?;
        if !inserted {
            return Ok(None);
        }
        let entry = TranscriptEntry {
            id,
            source_key: source_key.into(),
            start_seconds,
            end_seconds,
            text: text.into(),
        };
        if export_guard.is_err() {
            inner.export_error = EXPORT_ERROR.into();
        } else if !inner.export_error.is_empty() {
            drop(export_guard);
            self.retry_export_locked(&mut inner, ALL_EXPORTS);
        } else if id == 1 {
            drop(export_guard);
            // A rename, edit or resume can regenerate the whole file between
            // any two appends. Use the same paragraph spacing in both paths.
            self.retry_export_locked(&mut inner, &["transcript.md"]);
        } else {
            let row = format!("\n{}\n", entry.markdown_with_speaker(label.as_deref()));
            if append_text(&self.directory.join("transcript.md"), &row).is_err() {
                inner.export_error = EXPORT_ERROR.into();
            }
        }
        Ok(Some(entry))
    }

    /// Lazy side table. Reading an older meeting does not create or modify it.
    pub fn corrections(&self) -> Result<Vec<TextCorrection>> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transcript_original')",
            [], |row| row.get(0)).map_err(db_error)?;
        if !exists {
            return Ok(Vec::new());
        }
        // Only select available local stages. Never change an old schema on read.
        let (automatic, edits) = if edits::enabled(db)? {
            (
                "COALESCE(e.before_text,t.text)",
                "LEFT JOIN transcript_edits e ON e.entry_id=t.id AND e.revision=1",
            )
        } else {
            ("t.text", "")
        };
        let (initial, first) = if has_first_pass(db)? {
            (
                "f.text",
                "LEFT JOIN transcript_first_pass f ON f.entry_id=t.id",
            )
        } else {
            ("NULL", "")
        };
        let suggestion = if has_suggestions(db)? {
            "(SELECT text FROM transcript_suggestion WHERE entry_id=t.id)"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT t.start_seconds,o.original,{automatic},{initial},{suggestion}
             FROM transcript_original o JOIN transcript t ON t.id=o.entry_id
             {edits} {first} ORDER BY o.entry_id"
        );
        let mut query = db.prepare(&sql).map_err(db_error)?;
        query
            .query_map([], |row| {
                Ok(TextCorrection {
                    start_seconds: row.get(0)?,
                    original: row.get(1)?,
                    text: row.get(2)?,
                    unprompted: row.get(3)?,
                    suggestion: row.get(4)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)
    }

    /// Read a consistent snapshot without opening a meeting for edits, export or recovery.
    pub fn recorded_turns(
        directory: &Path,
    ) -> Result<(MeetingMetadata, Vec<TranscriptEntry>, Option<Speakers>)> {
        let (meta, turns, speakers, _) = Self::recorded_voice_data(directory)?;
        Ok((meta, turns, speakers))
    }

    /// Read speaker assignments and any saved clip times in the same snapshot.
    pub fn recorded_voice_data(
        directory: &Path,
    ) -> Result<(
        MeetingMetadata,
        Vec<TranscriptEntry>,
        Option<Speakers>,
        Option<String>,
    )> {
        crate::deletion::reject_link(directory)?;
        crate::deletion::reject_link(&directory.join(DATABASE))?;
        let mut db = read_database(directory)?;
        let tx = db.transaction().map_err(db_error)?;
        let meta = metadata_locked(&tx)?;
        let turns = entries_locked(&tx, 0, last_entry_locked(&tx)?)?;
        let speakers = Speakers::read(&tx)?;
        let index = Self::read_review_index(&tx)?;
        Ok((meta, turns, speakers, index))
    }

    pub fn entries(&self, after: i64, through: Option<i64>) -> Result<Vec<TranscriptEntry>> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        let through = match through {
            Some(through) => through,
            None => last_entry_locked(db)?,
        };
        entries_locked(db, after, through)
    }

    pub fn pending_batch(&self, through: i64, max_chars: usize) -> Result<Vec<TranscriptEntry>> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        let cursor = metadata_locked(db)?.summary_cursor;
        let mut statement = db.prepare(segments::query(db)?).map_err(db_error)?;
        let rows = statement
            .query_map(params![cursor, through], transcript_row)
            .map_err(db_error)?;
        let mut selected = Vec::new();
        let mut count = 0;
        for row in rows {
            let entry = row.map_err(db_error)?;
            let size = entry.markdown().chars().count();
            if !selected.is_empty() && size > max_chars - count {
                break;
            }
            if size > max_chars {
                return Err(MeetingError::request_failed("单条转写超过总结输入预算"));
            }
            selected.push(entry);
            count += size;
        }
        Ok(selected)
    }

    pub fn summaries(&self) -> Result<Vec<MeetingSummary>> {
        summaries_locked(self.inner.lock().db()?)
    }

    pub fn last_summary(&self) -> Result<Option<MeetingSummary>> {
        self.inner
            .lock()
            .db()?
            .query_row(
                &format!("{SUMMARIES} ORDER BY id DESC LIMIT 1"),
                [],
                summary_row,
            )
            .optional()
            .map_err(db_error)
    }

    pub fn save_summary(
        &self,
        entries: &[TranscriptEntry],
        text: &str,
        model: &str,
    ) -> Result<MeetingSummary> {
        let text = strip(text);
        let Some((first, last)) = entries
            .first()
            .zip(entries.last())
            .filter(|_| !text.is_empty())
        else {
            return Err(MeetingError::request_failed("总结内容或范围为空"));
        };
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let cursor = metadata_locked(&tx)?.summary_cursor;
        let end = cursor + entries.len() as i64;
        let expected = entries_locked(&tx, cursor, end)?;
        if expected.as_slice() != entries {
            return Err(MeetingError::request_failed("总结范围与当前进度不一致"));
        }
        finite_time(first.start_seconds)?;
        finite_time(last.end_seconds)?;
        let created_at = utc_now();
        tx.execute(
            "INSERT INTO summary(first_entry,last_entry,start_seconds,end_seconds,text,model,created_at)
             VALUES(?,?,?,?,?,?,?)",
            params![cursor + 1,end,first.start_seconds,last.end_seconds,text,model,created_at],
        ).map_err(db_error)?;
        let id = tx.last_insert_rowid();
        tx.execute("UPDATE meeting SET summary_cursor=?", [end])
            .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        let exports = if inner.export_error.is_empty() {
            SUMMARY_EXPORTS
        } else {
            ALL_EXPORTS
        };
        self.retry_export_locked(&mut inner, exports);
        inner
            .db()?
            .query_row(&format!("{SUMMARIES} WHERE id=?"), [id], summary_row)
            .map_err(db_error)
    }

    pub fn record_summary_error(&self, message: &str) -> Result<()> {
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        tx.execute(
            "INSERT INTO summary_error(message,created_at) VALUES(?,?)",
            params![message, utc_now()],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)
    }

    pub fn summary_errors(&self) -> Result<Vec<SummaryErrorEntry>> {
        let inner = self.inner.lock();
        let mut statement = inner
            .db()?
            .prepare("SELECT id,message,created_at FROM summary_error ORDER BY id")
            .map_err(db_error)?;
        statement
            .query_map([], |row| {
                Ok(SummaryErrorEntry {
                    id: row.get(0)?,
                    message: row.get(1)?,
                    created_at: row.get(2)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)
    }

    pub fn set_status(&self, status: &str, ended: bool) -> Result<()> {
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        tx.execute(
            "UPDATE meeting SET status=?, ended_at=COALESCE(?,ended_at)",
            params![status, ended.then(utc_now)],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        self.retry_export_locked(&mut inner, ALL_EXPORTS);
        Ok(())
    }

    pub fn rename(&self, title: &str) -> Result<MeetingMetadata> {
        let title = strip(title);
        if title.is_empty() || title.contains(['\n', '\r']) {
            return Err(MeetingError::request_failed("会议名称须为非空单行文字"));
        }
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        tx.execute("UPDATE meeting SET title=?", [title])
            .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        self.retry_export_locked(&mut inner, ALL_EXPORTS);
        metadata_locked(inner.db()?)
    }

    pub fn content(&self, kind: &str) -> Result<String> {
        if !matches!(kind, "all" | "transcript" | "summaries") {
            return Err(MeetingError::request_failed("不支持的会议内容类型"));
        }
        content_locked(self.inner.lock().db()?, kind, true)
    }

    pub fn context_snapshot(&self) -> Result<MeetingContextSnapshot> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        Ok(MeetingContextSnapshot {
            meeting_id: metadata_locked(db)?.id,
            through_entry: last_entry_locked(db)?,
            content: content_locked(db, "all", false)?,
        })
    }

    pub fn export(&self) -> Result<PathBuf> {
        let mut inner = self.inner.lock();
        self.write_exports_locked(&inner, ALL_EXPORTS)?;
        inner.export_error.clear();
        Ok(self.directory.clone())
    }

    /// Use the same rows for the view and its exports. A timestamp or length
    /// alone would miss a truncated or edited projection restored from backup.
    pub fn read_for_open(
        &self,
    ) -> Result<(MeetingMetadata, Vec<TranscriptEntry>, Vec<MeetingSummary>)> {
        let mut inner = self.inner.lock();
        let export_guard = crate::ownership::acquire(&self.directory.join(".lc-export.lock"));
        let view = inner.db()?.unchecked_transaction().map_err(db_error)?;
        let db = &view;
        let meta = metadata_locked(db)?;
        let entries = entries_locked(db, 0, last_entry_locked(db)?)?;
        let summaries = summaries_locked(db)?;
        let ok = export_guard.is_ok()
            && self
                .write_rows(
                    db,
                    &meta,
                    Some(&entries),
                    Some(&summaries),
                    ALL_EXPORTS,
                    true,
                )
                .is_ok();
        drop(view);
        inner.export_error = if ok {
            String::new()
        } else {
            EXPORT_ERROR.into()
        };
        Ok((meta, entries, summaries))
    }

    pub fn retry_export(&self) -> bool {
        self.retry_export_locked(&mut self.inner.lock(), ALL_EXPORTS)
    }

    fn retry_export_locked(&self, inner: &mut Inner, names: &[&str]) -> bool {
        let ok = self.write_exports_locked(inner, names).is_ok();
        inner.export_error = if ok {
            String::new()
        } else {
            EXPORT_ERROR.into()
        };
        ok
    }

    fn write_exports_locked(&self, inner: &Inner, names: &[&str]) -> Result<()> {
        let _owner =
            crate::ownership::acquire(&self.directory.join(".lc-export.lock")).map_err(io_error)?;
        let view = inner.db()?.unchecked_transaction().map_err(db_error)?;
        let db = &view;
        let meta = metadata_locked(db)?;
        let entries = names
            .contains(&"transcript.md")
            .then(|| entries_locked(db, 0, last_entry_locked(db)?))
            .transpose()?;
        let summaries = names
            .contains(&"summaries.md")
            .then(|| summaries_locked(db))
            .transpose()?;
        self.write_rows(
            db,
            &meta,
            entries.as_deref(),
            summaries.as_deref(),
            names,
            false,
        )
    }

    fn write_rows(
        &self,
        db: &Connection,
        meta: &MeetingMetadata,
        entries: Option<&[TranscriptEntry]>,
        summaries: Option<&[MeetingSummary]>,
        names: &[&str],
        repair: bool,
    ) -> Result<()> {
        for name in names {
            let rendered = match *name {
                "transcript.md" => {
                    render_content(meta, entries, None, Speakers::read(db)?.as_ref())
                }
                "summaries.md" => render_content(meta, None, summaries, None),
                _ => {
                    let value = serde_json::to_value(&meta)
                        .map_err(|error| MeetingError::request_failed(error.to_string()))?;
                    json_dumps(
                        &value,
                        JsonOptions {
                            ensure_ascii: false,
                            indent: Some(2),
                            ..JsonOptions::default()
                        },
                    )
                    .map_err(|error| MeetingError::request_failed(error.to_string()))?
                }
            };
            let dest = self.directory.join(name);
            let bytes = disk_text(&rendered);
            if repair
                && dest
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                && fs::read(&dest).is_ok_and(|data| data == bytes.as_bytes())
            {
                continue;
            }
            let temporary = self.directory.join(format!("{name}.tmp"));
            crate::deletion::reject_link(&temporary)?;
            fs::write(&temporary, bytes.as_bytes()).map_err(io_error)?;
            fs::rename(temporary, self.directory.join(name)).map_err(io_error)?;
        }
        Ok(())
    }

    pub fn close(&self) -> Result<()> {
        let mut inner = self.inner.lock();
        if let Some(db) = inner.db.take()
            && let Err((db, error)) = db.close()
        {
            inner.db = Some(db);
            return Err(db_error(error));
        }
        Ok(())
    }
}

fn metadata_locked(db: &Connection) -> Result<MeetingMetadata> {
    db.query_row("SELECT * FROM meeting", [], |row| {
        Ok(MeetingMetadata {
            id: row.get("id")?,
            title: row.get("title")?,
            started_at: row.get("started_at")?,
            ended_at: row.get("ended_at")?,
            status: row.get("status")?,
            summary_cursor: row.get("summary_cursor")?,
            file_progress: if row.as_ref().column_index("file_processed_ms").is_ok() {
                Some(FileProgress {
                    processed_ms: row.get("file_processed_ms")?,
                    total_ms: row.get("file_total_ms")?,
                    committed_chunks: row
                        .as_ref()
                        .column_index("file_chunks")
                        .ok()
                        .map(|i| row.get(i))
                        .transpose()?
                        .flatten(),
                    eof: row
                        .as_ref()
                        .column_index("file_eof")
                        .ok()
                        .map(|i| row.get(i))
                        .transpose()?
                        .unwrap_or(false),
                })
            } else {
                None
            },
        })
    })
    .map_err(db_error)
}

fn last_entry_locked(db: &Connection) -> Result<i64> {
    if segments::enabled(db)? {
        return db
            .query_row("SELECT COUNT(*) FROM transcript_order", [], |row| {
                row.get(0)
            })
            .map_err(db_error);
    }
    db.query_row("SELECT COALESCE(MAX(id),0) FROM transcript", [], |row| {
        row.get(0)
    })
    .map_err(db_error)
}

fn validated_seconds(row: &Row<'_>, column: usize) -> rusqlite::Result<f64> {
    let value = row.get(column)?;
    finite_time(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Real,
            Box::new(error),
        )
    })?;
    Ok(value)
}

fn finite_time(value: f64) -> Result<()> {
    if !value.is_finite() {
        return Err(MeetingError::request_failed("转写时间范围无效"));
    }
    Ok(())
}

fn transcript_row(row: &Row<'_>) -> rusqlite::Result<TranscriptEntry> {
    Ok(TranscriptEntry {
        id: row.get(0)?,
        source_key: row.get(1)?,
        start_seconds: validated_seconds(row, 2)?,
        end_seconds: validated_seconds(row, 3)?,
        text: row.get(4)?,
    })
}

fn entries_locked(db: &Connection, after: i64, through: i64) -> Result<Vec<TranscriptEntry>> {
    let mut statement = db.prepare(segments::query(db)?).map_err(db_error)?;
    statement
        .query_map(params![after, through], transcript_row)
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)
}

fn summary_row(row: &Row<'_>) -> rusqlite::Result<MeetingSummary> {
    Ok(MeetingSummary {
        id: row.get(0)?,
        first_entry: row.get(1)?,
        last_entry: row.get(2)?,
        start_seconds: validated_seconds(row, 3)?,
        end_seconds: validated_seconds(row, 4)?,
        text: row.get(5)?,
        model: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn summaries_locked(db: &Connection) -> Result<Vec<MeetingSummary>> {
    let mut statement = db
        .prepare(&format!("{SUMMARIES} ORDER BY id"))
        .map_err(db_error)?;
    statement
        .query_map([], summary_row)
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)
}

fn content_locked(db: &Connection, kind: &str, labels: bool) -> Result<String> {
    let meta = metadata_locked(db)?;
    let entries = matches!(kind, "all" | "transcript")
        .then(|| entries_locked(db, 0, last_entry_locked(db)?))
        .transpose()?;
    let summaries = matches!(kind, "all" | "summaries")
        .then(|| summaries_locked(db))
        .transpose()?;
    let speakers = if labels && entries.is_some() {
        Speakers::read(db)?
    } else {
        None
    };
    Ok(render_content(
        &meta,
        entries.as_deref(),
        summaries.as_deref(),
        speakers.as_ref(),
    ))
}

fn render_content(
    meta: &MeetingMetadata,
    entries: Option<&[TranscriptEntry]>,
    summaries: Option<&[MeetingSummary]>,
    speakers: Option<&Speakers>,
) -> String {
    let mut parts = vec![format!("# {}\n\n开始时间：{}", meta.title, meta.started_at)];
    if let Some(entries) = entries {
        let rendered = entries
            .iter()
            .map(|entry| speakers.map_or_else(|| entry.markdown(), |state| state.render(entry)))
            .collect::<Vec<_>>();
        parts.push(format!("## 会议转写\n\n{}", rendered.join("\n\n")));
    }
    if let Some(summaries) = summaries {
        let rendered = summaries
            .iter()
            .map(|summary| {
                format!(
                    "### {}–{}\n\n{}",
                    timestamp(summary.start_seconds),
                    timestamp(summary.end_seconds),
                    summary.text,
                )
            })
            .collect::<Vec<_>>();
        parts.push(format!("## 分时段总结\n\n{}", rendered.join("\n\n")));
    }
    parts.join("\n\n") + "\n"
}

fn disk_text(text: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(text.replace('\n', "\r\n"))
    } else {
        Cow::Borrowed(text)
    }
}

fn append_text(path: &Path, text: &str) -> Result<()> {
    crate::deletion::reject_link(path)?;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(disk_text(text).as_bytes()))
        .map_err(io_error)
}

// meeting.json is an export. It can lag a committed rename even when it parses
// and has a recent timestamp (the commit may still be in the WAL).
fn list_metadata(directory: &Path) -> Result<MeetingMetadata> {
    let db = read_database(directory)?;
    // A single busy file must not stall the entire sidebar for five seconds.
    db.busy_timeout(Duration::from_millis(25))
        .map_err(db_error)?;
    metadata_locked(&db)
}

pub fn list_meetings(root: &Path) -> Result<Vec<MeetingListItem>> {
    list_with(root, list_metadata)
}

// Keep only metadata from the last successful listing, never a connection or
// a transcript. Live WALs can change without touching the database timestamp.
type DatabaseStamp = (SystemTime, Option<SystemTime>, u64);

fn stable_stamp(directory: &Path) -> Option<DatabaseStamp> {
    match fs::symlink_metadata(directory.join("meeting.sqlite3-wal")) {
        Ok(wal) if wal.is_file() && wal.len() == 0 => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return None,
    }
    let db = fs::metadata(directory.join(DATABASE)).ok()?;
    Some((db.modified().ok()?, db.created().ok(), db.len()))
}

#[derive(Default)]
pub struct MeetingListCache {
    entries: HashMap<PathBuf, (DatabaseStamp, MeetingMetadata)>,
}

impl MeetingListCache {
    pub fn invalidate(&mut self, directory: &Path) {
        self.entries.remove(directory);
    }

    pub fn list(&mut self, root: &Path) -> Result<Vec<MeetingListItem>> {
        let mut fresh = HashMap::new();
        let meetings = list_with(root, |directory| {
            let before = stable_stamp(directory);
            if let Some((stamp, meta)) = self.entries.get(directory)
                && Some(*stamp) == before
            {
                fresh.insert(directory.to_owned(), (*stamp, meta.clone()));
                return Ok(meta.clone());
            }
            let meta = list_metadata(directory)?;
            if let Some(stamp) = before
                && Some(stamp) == stable_stamp(directory)
            {
                fresh.insert(directory.to_owned(), (stamp, meta.clone()));
            }
            Ok(meta)
        })?;
        self.entries = fresh;
        Ok(meetings)
    }
}

fn list_with(
    root: &Path,
    mut metadata: impl FnMut(&Path) -> Result<MeetingMetadata>,
) -> Result<Vec<MeetingListItem>> {
    let directories = match fs::read_dir(root) {
        Ok(entries) => entries,
        // A fresh installation has no meetings directory until the first save.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(error)),
    };
    let mut paths = Vec::new();
    for entry in directories {
        let entry = entry.map_err(io_error)?;
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name().to_str().is_some()
        {
            paths.push(entry.path());
        }
    }
    paths.sort_unstable_by(|left, right| {
        #[cfg(windows)]
        {
            left.to_string_lossy()
                .to_lowercase()
                .cmp(&right.to_string_lossy().to_lowercase())
        }
        #[cfg(not(windows))]
        {
            left.cmp(right)
        }
    });
    let mut meetings = Vec::new();
    for directory in paths.into_iter().rev() {
        if crate::deletion::reject_link(&directory).is_err()
            || crate::deletion::reject_link(&directory.join(DATABASE)).is_err()
        {
            continue;
        }
        let Ok(meta) = metadata(&directory) else {
            continue;
        };
        meetings.push(MeetingListItem {
            id: meta.id,
            title: meta.title,
            started_at: meta.started_at,
            ended_at: meta.ended_at,
            status: meta.status,
            summary_cursor: meta.summary_cursor,
            file_progress: meta.file_progress,
            directory,
        });
    }
    Ok(meetings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_transcript_matches_full_export_after_appends_rename_and_resume() {
        let root = std::env::temp_dir().join(format!("lc-append-{}", Uuid::new_v4()));
        let check = |store: &MeetingStore| {
            let disk = fs::read_to_string(store.directory().join("transcript.md")).unwrap();
            assert_eq!(disk, disk_text(&store.content("transcript").unwrap()));
        };
        let live = MeetingStore::create(&root, "合成会议").unwrap();
        live.append("a", 0., 1., "第一句").unwrap();
        check(&live);
        live.append("b", 1., 2., "第二句").unwrap();
        check(&live);
        live.rename("改名").unwrap();
        live.append("c", 2., 3., "第三句").unwrap();
        check(&live);
        live.close().unwrap();

        let file = MeetingStore::create_file(&root, "合成文件").unwrap();
        file.bind_file("synthetic", Some(2000)).unwrap();
        file.commit_file_window(0, 0., 1., "暂停前", 1., false)
            .unwrap();
        file.set_status("stopped", true).unwrap();
        file.begin_resume(1, "synthetic").unwrap();
        file.commit_file_window(1, 1., 2., "续写后", 2., true)
            .unwrap();
        check(&file);
        file.close().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn summary_waits_for_an_independent_writer_before_reading_the_cursor() {
        let root = std::env::temp_dir().join(format!("lc-summary-{}", Uuid::new_v4()));
        let store = MeetingStore::create(&root, "合成会议").unwrap();
        let entry = store.append("a", 0., 1., "摘要输入").unwrap().unwrap();
        let writer = Connection::open(store.directory().join(DATABASE)).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::thread::scope(|scope| {
            let (started, wait) = std::sync::mpsc::channel();
            let target = &store;
            let saving = scope.spawn(move || {
                started.send(()).unwrap();
                target.save_summary(&[entry], "合成总结", "fixture")
            });
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            std::thread::sleep(Duration::from_millis(60));
            writer.execute_batch("COMMIT").unwrap();
            saving.join().unwrap().unwrap();
        });
        assert_eq!(store.metadata().unwrap().summary_cursor, 1);
        drop(writer);
        store.close().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn listing_recovers_an_uncheckpointed_meeting_without_allowing_edits() {
        let root = std::env::temp_dir().join(format!("lc-wal-{}", Uuid::new_v4()));
        let original = MeetingStore::create(&root.join("original"), "原名").unwrap();
        let restored = root.join("restored");
        let copy = restored.join("interrupted");
        fs::create_dir_all(&copy).unwrap();
        {
            let inner = original.inner.lock();
            let db = inner.db().unwrap();
            db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;")
                .unwrap();
            db.execute("UPDATE meeting SET title='已提交'", []).unwrap();
            // Snapshot only the database and its live WAL, with no shared index.
            for file in [DATABASE, "meeting.sqlite3-wal"] {
                assert!(fs::copy(original.directory().join(file), copy.join(file)).unwrap() > 0);
            }
        }
        original.close().unwrap();
        let list = list_meetings(&restored).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "已提交");
        let reader = read_database(&copy).unwrap();
        assert!(
            reader
                .execute("UPDATE meeting SET title='不应写入'", [])
                .is_err()
        );
        drop(reader);
        let target = crate::deletion::meeting_for_deletion(&restored, &copy).unwrap();
        assert_eq!(target.title, "已提交");
        let reopened = MeetingStore::open(&copy).unwrap();
        assert_eq!(reopened.metadata().unwrap().title, "已提交");
        reopened.close().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn python_ddl_and_connection_pragmas() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/meeting_store.json")).unwrap();
        assert_eq!(SCHEMA, fixture["ddl"].as_str().unwrap());

        let root = std::env::temp_dir().join(format!("lc-meetings-pragmas-{}", Uuid::new_v4()));
        let store = MeetingStore::create(&root, "合成夹具").unwrap();
        {
            let inner = store.inner.lock();
            let db = inner.db().unwrap();
            let mode: String = db
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap();
            let synchronous: i64 = db
                .query_row("PRAGMA synchronous", [], |row| row.get(0))
                .unwrap();
            let timeout: i64 = db
                .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            assert_eq!(synchronous, 2);
            assert_eq!(timeout, 5000);
        }
        store.close().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
