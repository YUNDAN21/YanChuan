use std::fs;
use std::path::Path;

use lc_pycompat::strip;
use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::deletion::path_error;
use crate::store::{db_error, utc_now};
use crate::{MeetingError, Result};

const SCHEMA: &str = "
                CREATE TABLE IF NOT EXISTS note_group(
                    id TEXT PRIMARY KEY, title TEXT NOT NULL, meeting_id TEXT UNIQUE,
                    created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS note(
                    id TEXT PRIMARY KEY, group_id TEXT NOT NULL REFERENCES note_group(id)
                    ON DELETE CASCADE, title TEXT NOT NULL, content TEXT NOT NULL,
                    source_request_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                    UNIQUE(group_id, source_request_id));
            ";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteGroup {
    pub id: String,
    pub title: String,
    pub meeting_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteGroupCount {
    pub id: String,
    pub title: String,
    pub meeting_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub note_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub group_id: String,
    pub title: String,
    pub content: String,
    pub source_request_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize)]
pub struct NoteTitle {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Serialize)]
pub struct NoteBranch {
    pub group: NoteTitle,
    pub notes: Vec<NoteTitle>,
}

pub struct NoteStore {
    db: Mutex<Option<Connection>>,
}

impl NoteStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(path_error)?;
        }
        let db = Connection::open(path).map_err(db_error)?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")
            .map_err(db_error)?;
        db.execute_batch(SCHEMA).map_err(db_error)?;
        Ok(Self {
            db: Mutex::new(Some(db)),
        })
    }

    pub fn tree(&self) -> Result<Vec<NoteBranch>> {
        let db = self.connection()?;
        let mut statement = db
            .prepare(
                "SELECT g.id, g.title, n.id, n.title FROM note_group g
             LEFT JOIN note n ON n.group_id=g.id
             ORDER BY g.updated_at DESC, g.id, n.updated_at DESC, n.id",
            )
            .map_err(db_error)?;
        let mut rows = statement.query([]).map_err(db_error)?;
        let mut branches = Vec::<NoteBranch>::new();
        while let Some(row) = rows.next().map_err(db_error)? {
            let id: String = row.get(0).map_err(db_error)?;
            if branches.last().is_none_or(|b| b.group.id != id) {
                branches.push(NoteBranch {
                    group: NoteTitle {
                        id,
                        title: row.get(1).map_err(db_error)?,
                    },
                    notes: Vec::new(),
                });
            }
            if let Some(id) = row.get(2).map_err(db_error)? {
                branches.last_mut().unwrap().notes.push(NoteTitle {
                    id,
                    title: row.get(3).map_err(db_error)?,
                });
            }
        }
        Ok(branches)
    }

    pub fn groups(&self) -> Result<Vec<NoteGroupCount>> {
        let db = self.connection()?;
        let mut statement = db
            .prepare(
                "SELECT g.*, COUNT(n.id) AS note_count FROM note_group g
                LEFT JOIN note n ON n.group_id=g.id GROUP BY g.id
                ORDER BY g.updated_at DESC, g.id",
            )
            .map_err(db_error)?;
        statement
            .query_map([], |row| {
                let group = group_from_row(row)?;
                Ok(NoteGroupCount {
                    id: group.id,
                    title: group.title,
                    meeting_id: group.meeting_id,
                    created_at: group.created_at,
                    updated_at: group.updated_at,
                    note_count: row.get(5)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)
    }

    pub fn create_group(&self, title: &str, meeting_id: Option<&str>) -> Result<NoteGroup> {
        let title = title_text(title)?;
        self.write(|db| {
            if let Some(meeting_id) = meeting_id.filter(|id| !id.is_empty())
                && let Some(group) = db
                    .query_row(
                        "SELECT * FROM note_group WHERE meeting_id=?",
                        [meeting_id],
                        group_from_row,
                    )
                    .optional()
                    .map_err(db_error)?
            {
                return Ok(group);
            }
            let id = Uuid::new_v4().simple().to_string();
            let now = utc_now();
            db.execute(
                "INSERT INTO note_group VALUES(?,?,?,?,?)",
                params![id, title, meeting_id, now, now],
            )
            .map_err(db_error)?;
            group_by_id(db, &id)
        })
    }

    pub fn rename_group(&self, group_id: &str, title: &str) -> Result<NoteGroup> {
        self.write(|db| {
            group_by_id(db, group_id)?;
            db.execute(
                "UPDATE note_group SET title=?,updated_at=? WHERE id=?",
                params![title_text(title)?, utc_now(), group_id],
            )
            .map_err(db_error)?;
            group_by_id(db, group_id)
        })
    }

    pub fn delete_group(&self, group_id: &str) -> Result<()> {
        self.write(|db| {
            group_by_id(db, group_id)?;
            db.execute("DELETE FROM note_group WHERE id=?", [group_id])
                .map_err(db_error)?;
            Ok(())
        })
    }

    pub fn list(&self, group_id: &str) -> Result<Vec<Note>> {
        let mut connection = self.connection()?;
        let db = connection.transaction().map_err(db_error)?;
        group_by_id(&db, group_id)?;
        let mut statement = db
            .prepare("SELECT * FROM note WHERE group_id=? ORDER BY updated_at DESC,id")
            .map_err(db_error)?;
        statement
            .query_map([group_id], note_from_row)
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)
    }

    pub fn get(&self, note_id: &str) -> Result<Note> {
        let connection = self.connection()?;
        note_by_id(&connection, note_id)
    }

    pub fn create(
        &self,
        group_id: &str,
        title: &str,
        content: &str,
        source_request_id: Option<&str>,
    ) -> Result<Note> {
        let title = title_text(title)?;
        self.write(|db| {
            group_by_id(db, group_id)?;
            if let Some(request_id) = source_request_id.filter(|id| !id.is_empty())
                && let Some(note) = db
                    .query_row(
                        "SELECT * FROM note WHERE group_id=? AND source_request_id=?",
                        [group_id, request_id],
                        note_from_row,
                    )
                    .optional()
                    .map_err(db_error)?
            {
                return Ok(note);
            }
            let id = Uuid::new_v4().simple().to_string();
            let now = utc_now();
            db.execute(
                "INSERT INTO note VALUES(?,?,?,?,?,?,?)",
                params![id, group_id, title, content, source_request_id, now, now],
            )
            .map_err(db_error)?;
            touch_group(db, group_id, &now)?;
            note_by_id(db, &id)
        })
    }

    pub fn update(&self, note_id: &str, title: &str, content: &str) -> Result<Note> {
        let title = title_text(title)?;
        self.write(|db| {
            let note = note_by_id(db, note_id)?;
            let now = utc_now();
            db.execute(
                "UPDATE note SET title=?,content=?,updated_at=? WHERE id=?",
                params![title, content, now, note_id],
            )
            .map_err(db_error)?;
            touch_group(db, &note.group_id, &now)?;
            note_by_id(db, note_id)
        })
    }

    pub fn delete(&self, note_id: &str) -> Result<()> {
        self.write(|db| {
            note_by_id(db, note_id)?;
            db.execute("DELETE FROM note WHERE id=?", [note_id])
                .map_err(db_error)?;
            Ok(())
        })
    }

    pub fn close(&self) -> Result<()> {
        let mut connection = self.db.lock();
        if let Some(db) = connection.take()
            && let Err((db, error)) = db.close()
        {
            *connection = Some(db);
            return Err(db_error(error));
        }
        Ok(())
    }

    fn connection(&self) -> Result<MappedMutexGuard<'_, Connection>> {
        MutexGuard::try_map(self.db.lock(), Option::as_mut)
            .map_err(|_| MeetingError::request_failed("Cannot operate on a closed database."))
    }

    fn write<T>(&self, action: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut connection = self.connection()?;
        // Serialize lookup and insert even when callers use different short-lived handles.
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let value = action(&tx)?;
        tx.commit().map_err(db_error)?;
        Ok(value)
    }
}

fn group_from_row(row: &Row<'_>) -> rusqlite::Result<NoteGroup> {
    Ok(NoteGroup {
        id: row.get(0)?,
        title: row.get(1)?,
        meeting_id: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn note_from_row(row: &Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: row.get(0)?,
        group_id: row.get(1)?,
        title: row.get(2)?,
        content: row.get(3)?,
        source_request_id: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn group_by_id(db: &Connection, id: &str) -> Result<NoteGroup> {
    db.query_row("SELECT * FROM note_group WHERE id=?", [id], group_from_row)
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| MeetingError::request_failed("笔记分组不存在"))
}

fn note_by_id(db: &Connection, id: &str) -> Result<Note> {
    db.query_row("SELECT * FROM note WHERE id=?", [id], note_from_row)
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| MeetingError::request_failed("笔记不存在"))
}

fn touch_group(db: &Connection, group_id: &str, now: &str) -> Result<()> {
    db.execute(
        "UPDATE note_group SET updated_at=? WHERE id=?",
        [now, group_id],
    )
    .map_err(db_error)?;
    Ok(())
}

pub fn title_text(value: &str) -> Result<&str> {
    let title = strip(value);
    if title.is_empty() || value.contains(['\n', '\r']) {
        return Err(MeetingError::request_failed("名称须为非空单行文字"));
    }
    Ok(title)
}
