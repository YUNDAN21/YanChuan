use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{MeetingError, Result, TranscriptEntry};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceChunk {
    pub id: usize,
    pub entry_id: i64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct MeetingReference {
    pub meeting_id: String,
    pub title: String,
    pub through_entry: i64,
    pub chunks: Vec<ReferenceChunk>,
    pub source_tokens: usize,
}

impl MeetingReference {
    pub fn new(meeting_id: &str, title: &str, entries: &[TranscriptEntry]) -> Self {
        let mut reference = Self {
            meeting_id: meeting_id.into(),
            title: title.into(),
            through_entry: 0,
            source_tokens: 0,
            chunks: Vec::new(),
        };
        reference.extend(entries);
        reference
    }

    pub(crate) fn extend(&mut self, entries: &[TranscriptEntry]) {
        let chunks = &mut self.chunks;
        let start = chunks.len();
        for entry in entries {
            let chars: Vec<_> = entry.text.chars().collect();
            for part in chars.chunks(600) {
                chunks.push(ReferenceChunk {
                    id: chunks.len(),
                    entry_id: entry.id,
                    start_seconds: entry.start_seconds,
                    end_seconds: entry.end_seconds,
                    text: part.iter().collect(),
                });
            }
        }
        if let Some(last) = entries.last() {
            self.through_entry = last.id;
        }
        self.source_tokens += chunks[start..]
            .iter()
            .map(|c| crate::chat_context::text_tokens(&c.text))
            .sum::<usize>();
    }

    pub fn overview(&self) -> String {
        let duration = self
            .chunks
            .iter()
            .map(|c| c.end_seconds)
            .reduce(f64::max)
            .map_or(serde_json::json!(0), |n| serde_json::json!(n));
        dump(&serde_json::json!({
            "title": self.title.chars().take(200).collect::<String>(),
            "chunks": self.chunks.len(), "through_entry": self.through_entry,
            "duration_seconds": duration,
            "source": "本地完整会议原文，可按片段编号搜索或读取；只包含提交问题时已确认的内容。"
        }))
    }

    fn page(limit: usize) -> Result<()> {
        if !(1..=8).contains(&limit) {
            return Err(MeetingError::request_failed("无效的原文分页参数"));
        }
        Ok(())
    }

    fn items(&self, cursor: usize, limit: usize, preview: usize) -> Result<Value> {
        Self::page(limit)?;
        let items: Vec<_> = self
            .chunks
            .iter()
            .skip(cursor)
            .take(limit)
            .map(|c| chunk_value(c, preview))
            .collect();
        let next = cursor.saturating_add(limit);
        Ok(
            serde_json::json!({"items": items, "next": (next < self.chunks.len()).then_some(next), "total": self.chunks.len()}),
        )
    }

    pub fn directory(&self, cursor: usize, limit: usize) -> Result<Value> {
        self.items(cursor, limit, 80)
    }

    pub fn read(&self, cursor: usize, limit: usize) -> Result<Value> {
        self.items(cursor, limit, usize::MAX)
    }

    pub fn search(&self, terms: &[String], cursor: usize, limit: usize) -> Result<Value> {
        Self::page(limit)?;
        if !(1..=8).contains(&terms.len())
            || terms
                .iter()
                .any(|t| lc_pycompat::strip(t).is_empty() || t.chars().count() > 80)
        {
            return Err(MeetingError::request_failed("搜索需要一至八个有效关键词"));
        }
        let terms: Vec<_> = terms
            .iter()
            .map(|t| crate::unicode_data::nfkc_casefold(lc_pycompat::strip(t)))
            .collect();
        let matches: Vec<_> = self
            .chunks
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let mut text = c.text.clone();
                if let Some(next) = self
                    .chunks
                    .get(i + 1)
                    .filter(|next| next.entry_id == c.entry_id)
                {
                    text.extend(next.text.chars().take(80));
                }
                let text = crate::unicode_data::nfkc_casefold(&text);
                let boundary = crate::unicode_data::nfkc_casefold(&c.text).chars().count();
                terms
                    .iter()
                    .any(|term| {
                        text.find(term)
                            .is_some_and(|pos| text[..pos].chars().count() < boundary)
                    })
                    .then_some(c)
            })
            .collect();
        let items: Vec<_> = matches
            .iter()
            .skip(cursor)
            .take(limit)
            .map(|c| chunk_value(c, 120))
            .collect();
        let next = cursor.saturating_add(limit);
        Ok(
            serde_json::json!({"items": items, "next": (next < matches.len()).then_some(next), "matches": matches.len(),
            "hint": "命中仅供定位，请读取完整片段及相邻片段，核对后续修订。"}),
        )
    }
}

fn chunk_value(chunk: &ReferenceChunk, preview: usize) -> Value {
    serde_json::json!({
        "id": chunk.id, "entry_id": chunk.entry_id, "start_seconds": chunk.start_seconds,
        "end_seconds": chunk.end_seconds, "text": chunk.text.chars().take(preview).collect::<String>()
    })
}

pub(crate) fn dump(value: &Value) -> String {
    lc_pycompat::json_dumps(
        value,
        lc_pycompat::JsonOptions {
            ensure_ascii: false,
            ..Default::default()
        },
    )
    .expect("valid meeting JSON")
}
