use std::path::{Path, PathBuf};

use lc_meetings::chat::ChatHistory;
use lc_meetings::notes::{NoteStore, title_text};
use lc_meetings::store::{MeetingListItem, list_meetings};
use lc_pycompat::{is_space, strip};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{Result, ServiceError};

pub struct NotesService {
    root: PathBuf,
}

impl NotesService {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
        }
    }

    fn store(&self) -> Result<NoteStore> {
        Ok(NoteStore::open(&self.root.join("data/notes.sqlite3"))?)
    }

    fn meeting(&self, id: &Value) -> Result<MeetingListItem> {
        list_meetings(&self.root.join("data/meetings"))?
            .into_iter()
            .find(|meeting| id.as_str() == Some(&meeting.id))
            .ok_or_else(|| ServiceError::request_failed("来源会议不存在"))
    }

    pub fn call(&self, action: &str, params: &Map<String, Value>) -> Result<Value> {
        crate::settings::bind_note_call(action, params)?;
        let id = |key: &str| -> Result<&str> {
            match &params[key] {
                Value::Array(_) => Err(ServiceError::request_failed(
                    "Error binding parameter 1: type 'list' is not supported",
                )),
                Value::Object(_) => Err(ServiceError::request_failed(
                    "Error binding parameter 1: type 'dict' is not supported",
                )),
                value => Ok(value.as_str().unwrap_or("")),
            }
        };
        let title = || -> Result<&str> {
            let value = params
                .get("title")
                .map_or(Some("新笔记"), Value::as_str)
                .ok_or_else(|| ServiceError::request_failed("名称须为非空单行文字"))?;
            Ok(title_text(value)?)
        };
        let content = || -> Result<&str> {
            params
                .get("content")
                .map_or(Some(""), Value::as_str)
                .ok_or_else(|| ServiceError::request_failed("笔记正文须为文字"))
        };
        match action {
            "meeting_group" => {
                let meeting = self.meeting(&params["meeting_id"])?;
                value(
                    self.store()?
                        .create_group(&meeting.title, Some(&meeting.id))?,
                )
            }
            "from_chat" => {
                let meeting = self.meeting(&params["meeting_id"])?;
                let history = ChatHistory::open(&meeting.directory)?;
                let messages = history.messages()?;
                history.close()?;
                let request_id = params["request_id"].as_str().unwrap_or("");
                let answer = messages
                    .iter()
                    .find(|m| {
                        params["request_id"].as_str() == Some(&m.request_id)
                            && m.role == "assistant"
                            && m.status == "completed"
                            && !strip(&m.text).is_empty()
                    })
                    .ok_or_else(|| ServiceError::request_failed("该回答尚未完成或不存在"))?;
                let question = messages
                    .iter()
                    .find(|m| m.request_id == request_id && m.role == "user")
                    .map_or("会议问答", |m| m.text.as_str());
                let title: String = question
                    .split(is_space)
                    .filter(|word| !word.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(80)
                    .collect();
                let title = if title.is_empty() {
                    "会议问答"
                } else {
                    &title
                };
                let notes = self.store()?;
                let group = notes.create_group(&meeting.title, Some(&meeting.id))?;
                value(notes.create(&group.id, title, &answer.text, Some(request_id))?)
            }
            _ => {
                let notes = self.store()?;
                match action {
                    "tree" => value(notes.tree()?),
                    "groups" => value(notes.groups()?),
                    "group.create" => value(notes.create_group(title()?, None)?),
                    "group.rename" => {
                        value(notes.rename_group(
                            id("group_id")?,
                            params["title"].as_str().unwrap_or(""),
                        )?)
                    }
                    "group.delete" => {
                        notes.delete_group(id("group_id")?)?;
                        Ok(Value::Bool(true))
                    }
                    "list" => value(notes.list(id("group_id")?)?),
                    "create" => {
                        let (title, content) = (title()?, content()?);
                        value(notes.create(id("group_id")?, title, content, None)?)
                    }
                    "update" => {
                        let (title, content) = (title()?, content()?);
                        value(notes.update(id("note_id")?, title, content)?)
                    }
                    "delete" => {
                        notes.delete(id("note_id")?)?;
                        Ok(Value::Bool(true))
                    }
                    _ => unreachable!("validated note operation"),
                }
            }
        }
    }
}

fn value<T: Serialize>(item: T) -> Result<Value> {
    serde_json::to_value(item).map_err(|error| ServiceError::request_failed(error.to_string()))
}
