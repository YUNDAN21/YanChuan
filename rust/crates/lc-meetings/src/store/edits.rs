//! Local, explicit transcript edits. The original recognition and automatic
//! spelling are independent of the undo stack and never enter the export.
use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{MeetingStore, TranscriptEntry, db_error, transcript_row};
use crate::{MeetingError, Result};

// A replacement pushes its own revision. An undo points back to its parent's
// head and always advances the revision, including when undo restores the base.
// The next replacement can therefore branch without reusing a stale revision.
pub(super) const SCHEMA: &str = "
    CREATE TABLE transcript_edits(
        entry_id INTEGER NOT NULL REFERENCES transcript(id),
        revision INTEGER NOT NULL CHECK(revision>0),
        before_text TEXT NOT NULL,
        parent INTEGER NOT NULL CHECK(parent>=0 AND parent<revision),
        head INTEGER NOT NULL CHECK(head>=0 AND head<=revision),
        PRIMARY KEY(entry_id,revision)
    ) WITHOUT ROWID;";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEdit {
    pub entry_id: i64,
    pub revision: u32,
    pub action: EditAction,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditAction {
    Replace {
        start_utf16: u32,
        end_utf16: u32,
        expected: String,
        replacement: String,
    },
    Undo {},
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct EditState {
    pub revision: u32,
    pub can_undo: bool,
    pub changed: bool,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
pub struct EditedText {
    pub entry: TranscriptEntry,
    pub state: EditState,
}

#[derive(Clone, Serialize)]
pub struct TextReview {
    pub entry_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unprompted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    pub original: String,
    pub automatic: String,
    pub current: String,
    pub state: EditState,
}

pub(super) fn enabled(db: &Connection) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transcript_edits')",
        [],
        |row| row.get(0),
    )
    .map_err(db_error)
}

fn require_edits(db: &Connection) -> Result<()> {
    if !enabled(db)? {
        return Err(MeetingError::request_failed(
            "旧会议仅支持添加到词库，不能修改原转写。",
        ));
    }
    Ok(())
}

fn stale() -> MeetingError {
    MeetingError::request_failed("所选文字或修订号已变化，请重新选择。")
}

fn entry(db: &Connection, id: i64) -> Result<TranscriptEntry> {
    db.query_row(
        "SELECT id,source_key,start_seconds,end_seconds,text FROM transcript WHERE id=?",
        [id],
        transcript_row,
    )
    .optional()
    .map_err(db_error)?
    .ok_or_else(stale)
}

pub(super) fn position(db: &Connection, id: i64) -> Result<(u32, u32)> {
    Ok(db.query_row("SELECT revision,head FROM transcript_edits WHERE entry_id=? ORDER BY revision DESC LIMIT 1",
        [id], |row| Ok((row.get(0)?,row.get(1)?))).optional().map_err(db_error)?.unwrap_or_default())
}

fn automatic(db: &Connection, item: &TranscriptEntry) -> Result<String> {
    Ok(db
        .query_row(
            "SELECT before_text FROM transcript_edits WHERE entry_id=? AND revision=1",
            [item.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?
        .unwrap_or_else(|| item.text.clone()))
}

// JS selections are UTF-16 code units. A cursor in the middle of a surrogate
// pair or beyond the end must fail, never round to an adjacent occurrence.
pub(super) fn byte_offset(text: &str, offset: u32) -> Result<usize> {
    let mut left = offset as usize;
    for (i, c) in text.char_indices() {
        if left == 0 {
            return Ok(i);
        }
        left = left.checked_sub(c.len_utf16()).ok_or_else(stale)?;
    }
    if left == 0 {
        Ok(text.len())
    } else {
        Err(stale())
    }
}

fn replace(text: &str, start: u32, end: u32, expected: &str, replacement: &str) -> Result<String> {
    if start >= end || expected.trim().is_empty() || expected.chars().count() > 512 {
        return Err(stale());
    }
    let range = byte_offset(text, start)?..byte_offset(text, end)?;
    if &text[range.clone()] != expected {
        return Err(stale());
    }
    if replacement.trim().is_empty()
        || replacement != replacement.trim()
        || replacement == expected
        || replacement.chars().count() > 512
        || replacement
            .chars()
            .any(|c| c.is_control() || "\u{2028}\u{2029}".contains(c))
    {
        return Err(MeetingError::request_failed(
            "请输入不同的更正内容，限 1 至 512 字，不能换行或带首尾空白。",
        ));
    }
    let mut next = text.to_owned();
    next.replace_range(range, replacement);
    Ok(next)
}

impl MeetingStore {
    /// None means a legacy database. Empty means the new format with no edits.
    pub fn edit_states(&self) -> Result<Option<BTreeMap<i64, EditState>>> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        if !enabled(db)? {
            return Ok(None);
        }
        let mut sql=db.prepare(
            "SELECT e.entry_id,e.revision,e.head>0,t.text<>base.before_text
             FROM (SELECT entry_id,MAX(revision) AS latest FROM transcript_edits GROUP BY entry_id) last
             JOIN transcript_edits e ON e.entry_id=last.entry_id AND e.revision=last.latest
             JOIN transcript_edits base ON base.entry_id=e.entry_id AND base.revision=1
             JOIN transcript t ON t.id=e.entry_id"
        ).map_err(db_error)?;
        let states = sql
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    EditState {
                        revision: row.get(1)?,
                        can_undo: row.get(2)?,
                        changed: row.get(3)?,
                    },
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)?;
        Ok(Some(states))
    }

    pub fn review_text(&self, id: i64) -> Result<TextReview> {
        let inner = self.inner.lock();
        let db = inner.db()?;
        require_edits(db)?;
        let current = entry(db, id)?;
        let (revision, head) = position(db, id)?;
        let automatic = automatic(db, &current)?;
        let originals:bool=db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='transcript_original')",
            [],|row|row.get(0)).map_err(db_error)?;
        let original = if originals {
            db.query_row(
                "SELECT original FROM transcript_original WHERE entry_id=?",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?
        } else {
            None
        };
        let unprompted = if super::has_first_pass(db)? {
            db.query_row(
                "SELECT text FROM transcript_first_pass WHERE entry_id=?",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?
        } else {
            None
        };
        let suggestion = if super::has_suggestions(db)? && current.text == automatic {
            db.query_row(
                "SELECT text FROM transcript_suggestion WHERE entry_id=?",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?
        } else {
            None
        };
        Ok(TextReview {
            suggestion,
            entry_id: id,
            unprompted,
            original: original.unwrap_or_else(|| automatic.clone()),
            state: EditState {
                revision,
                can_undo: head != 0,
                changed: automatic != current.text,
            },
            automatic,
            current: current.text,
        })
    }

    pub fn edit_text(&self, edit: TextEdit) -> Result<EditedText> {
        let mut inner = self.inner.lock();
        let tx = inner
            .db_mut()?
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        require_edits(&tx)?;
        let id = edit.entry_id;
        let mut item = entry(&tx, id)?;
        let (revision, parent) = position(&tx, id)?;
        if revision != edit.revision {
            return Err(stale());
        }
        let revision = revision.checked_add(1).ok_or_else(stale)?;
        let base = automatic(&tx, &item)?;
        let (text, head) = match edit.action {
            EditAction::Replace {
                start_utf16,
                end_utf16,
                expected,
                replacement,
            } => (
                replace(&item.text, start_utf16, end_utf16, &expected, &replacement)?,
                revision,
            ),
            EditAction::Undo {} => {
                if parent == 0 {
                    return Err(MeetingError::request_failed("本条没有可撤销的更正。"));
                }
                tx.query_row(
                    "SELECT before_text,parent FROM transcript_edits WHERE entry_id=? AND revision=? AND head=revision",
                    params![id,parent],|row|Ok((row.get(0)?,row.get(1)?))
                ).map_err(db_error)?
            }
        };
        tx.execute("INSERT INTO transcript_edits(entry_id,revision,before_text,parent,head) VALUES(?,?,?,?,?)",
            params![id,revision,item.text,parent,head]).map_err(db_error)?;
        let updated = tx
            .execute(
                "UPDATE transcript SET text=? WHERE id=? AND text=?",
                params![text, id, item.text],
            )
            .map_err(db_error)?;
        if updated != 1 {
            return Err(stale());
        }
        super::segments::text_changed(&tx, id)?;
        tx.commit().map_err(db_error)?;
        // In-flight chat requests retain their immutable snapshot. New ones
        // rebuild the body even though the last entry id has not changed.
        inner.reference_cache = None;
        if inner.export_error.is_empty() {
            self.retry_export_locked(&mut inner, &["transcript.md"]);
        } else {
            self.retry_export_locked(&mut inner, super::ALL_EXPORTS);
        }
        let state = EditState {
            revision,
            can_undo: head != 0,
            changed: text != base,
        };
        item.text = text;
        Ok(EditedText { entry: item, state })
    }
}
