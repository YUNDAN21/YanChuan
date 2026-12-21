use std::path::Path;
use std::sync::Arc;

use lc_meetings::MeetingStore;
use lc_meetings::chat::{
    ChatClient, ChatCoordinator, ChatRequest, build_chat_messages, chat_context_usage,
    chat_question,
};
use lc_meetings::chat_context::COMPACTION_PROMPT;
use lc_meetings::meeting_agent::{AGENT_PROMPT, MeetingAgent};
use lc_meetings::store::MeetingContextSnapshot;
use serde_json::{Value, json};

use crate::{MeetingSettings, Result, ServiceError};

pub type ChatClientFactory =
    dyn Fn(&MeetingSettings, &str) -> Result<Arc<dyn ChatClient>> + Send + Sync;

/// Queries can continue after a meeting switch. Deletion and shutdown release their handles.
pub trait ChatLifecycle: Send + Sync {
    fn forget(&self, meeting_id: &str, directory: &Path) -> Result<()>;
    fn close(&self) -> Result<()>;
}

/// Service-side resolution of profiles and meeting snapshots for the chat coordinator.
pub struct DesktopChat {
    coordinator: Arc<ChatCoordinator>,
    factory: Arc<ChatClientFactory>,
}

impl DesktopChat {
    pub fn new(coordinator: Arc<ChatCoordinator>, factory: Arc<ChatClientFactory>) -> Self {
        Self {
            coordinator,
            factory,
        }
    }

    pub fn list(&self, store: Option<&MeetingStore>) -> Result<Value> {
        let Some(store) = store else {
            return Ok(json!({"meeting_id": null, "messages": []}));
        };
        let snapshot = self
            .coordinator
            .snapshot(store.directory(), &store.metadata()?.id)?;
        Ok(json!(snapshot))
    }

    pub fn usage(
        &self,
        store: Option<&MeetingStore>,
        settings: &MeetingSettings,
        question: &Value,
    ) -> Result<Value> {
        let (reference, history, memory) = if let Some(store) = store {
            let reference = store.reference_snapshot()?;
            let chat = self
                .coordinator
                .snapshot(store.directory(), &reference.meeting_id)?;
            (Some(reference), chat.messages, Some(chat.context))
        } else {
            (None, Vec::new(), None)
        };
        let context = reference
            .as_ref()
            .map_or_else(String::new, |r| r.overview());
        let question = question_text(question)?;
        let capacity = settings
            .chat_context_tokens
            .ok_or_else(invalid_context_capacity)?;
        let mut usage = chat_context_usage(
            &context,
            &history,
            question,
            capacity.max(0) as usize,
            memory.as_ref(),
            AGENT_PROMPT,
            2048,
        );
        let (meeting_id, source_tokens, retrieval_mode) = if let Some(reference) = reference {
            let id = reference.meeting_id.clone();
            let source_tokens = reference.source_tokens;
            let question = chat_question(&history, question);
            let messages = build_chat_messages(&context, &history, &question, memory.as_ref());
            let agent = MeetingAgent::new(reference, None, usage.context_tokens, 256, true);
            let plan = agent.input_usage(&messages);
            if !plan.retrieval_mode {
                usage.meeting_tokens += plan.estimated_tokens - usage.estimated_tokens;
            }
            usage.estimated_tokens = plan.estimated_tokens;
            usage.tool_tokens = plan.tool_tokens;
            usage.total_tokens = usage.estimated_tokens + usage.reserved_tokens + usage.tool_tokens;
            usage.over_budget = usage.total_tokens > usage.context_tokens;
            (Some(id), source_tokens, plan.retrieval_mode)
        } else {
            (None, 0, true)
        };
        Ok(json!({
            "meeting_id": meeting_id,
            "source_tokens": source_tokens,
            "retrieval_mode": retrieval_mode,
            "estimated_tokens": usage.estimated_tokens,
            "reserved_tokens": usage.reserved_tokens,
            "total_tokens": usage.total_tokens,
            "context_tokens": capacity,
            "over_budget": usage.over_budget,
            "meeting_tokens": usage.meeting_tokens,
            "history_tokens": usage.history_tokens,
            "question_tokens": usage.question_tokens,
            "tool_tokens": usage.tool_tokens,
            "can_compress": usage.can_compress,
            "compressed": usage.compressed,
        }))
    }

    /// The optional profile ID is saved by the service after the first successful submission.
    pub fn send(
        &self,
        store: &MeetingStore,
        settings: &MeetingSettings,
        question: &Value,
    ) -> Result<(Value, Option<String>)> {
        let (profile, client) = self.client(settings, AGENT_PROMPT)?;
        let reference = store.reference_snapshot()?;
        let snapshot = MeetingContextSnapshot {
            meeting_id: reference.meeting_id.clone(),
            through_entry: reference.through_entry,
            content: reference.overview(),
        };
        let question = question_text(question)?;
        let capacity = settings.chat_context_tokens;
        let result = self
            .coordinator
            .send(
                ChatRequest {
                    directory: store.directory(),
                    question,
                    snapshot: &snapshot,
                    reference: Some(reference),
                    context_tokens: capacity.unwrap_or_default().max(0) as usize,
                    answer: None,
                },
                client,
            )
            .map_err(|error| {
                // A legacy null capacity fails when the coordinator reaches its budget check.
                if capacity.is_none()
                    && error.message == "聊天上下文超过预算，请压缩聊天历史或调整容量"
                {
                    invalid_context_capacity()
                } else {
                    error.into()
                }
            })?;
        Ok((json!(result), profile))
    }

    /// The optional profile ID is saved by the service after the first successful submission.
    pub fn compress(
        &self,
        store: &MeetingStore,
        settings: &MeetingSettings,
        meeting_id: &Value,
    ) -> Result<(Value, Option<String>)> {
        let id = require_meeting(store, meeting_id)?;
        let (profile, client) = self.client(settings, COMPACTION_PROMPT)?;
        let capacity = settings.chat_context_tokens.unwrap_or(0).max(0) as usize;
        let result = self
            .coordinator
            .compress(store.directory(), &id, client, capacity)?;
        Ok((json!(result), profile))
    }

    pub fn reset(&self, store: &MeetingStore, meeting_id: &Value) -> Result<Value> {
        let id = require_meeting(store, meeting_id)?;
        Ok(json!(
            self.coordinator.reset_context(store.directory(), &id)?
        ))
    }

    pub fn cancel_request(&self, meeting_id: &str, request_id: &str) -> Result<bool> {
        if request_id.is_empty() {
            return Ok(false);
        }
        Ok(self.coordinator.cancel(meeting_id, Some(request_id))?)
    }

    pub fn cancel(&self, store: Option<&MeetingStore>, request_id: &Value) -> Result<bool> {
        let Some(store) = store else {
            return Ok(false);
        };
        let id = store.metadata()?.id;
        let request = match request_id {
            Value::String(id) if !id.is_empty() => Some(id.as_str()),
            Value::Null | Value::Bool(false) | Value::String(_) => None,
            Value::Number(n) if n.as_f64() == Some(0.0) => None,
            Value::Array(items) if items.is_empty() => None,
            Value::Object(items) if items.is_empty() => None,
            _ => return Ok(false),
        };
        Ok(self.coordinator.cancel(&id, request)?)
    }

    fn client(
        &self,
        settings: &MeetingSettings,
        prompt: &str,
    ) -> Result<(Option<String>, Arc<dyn ChatClient>)> {
        let (profile, _) = settings.chat_settings(prompt)?;
        let client = (self.factory)(settings, prompt)?;
        Ok((
            settings.chat_api_profile.is_none().then_some(profile),
            client,
        ))
    }
}

fn require_meeting(store: &MeetingStore, meeting_id: &Value) -> Result<String> {
    let id = store.metadata()?.id;
    if meeting_id.as_str() != Some(&id) {
        return Err(ServiceError::request_failed(
            "当前会议已切换，请重新打开上下文设置",
        ));
    }
    Ok(id)
}

fn invalid_context_capacity() -> ServiceError {
    ServiceError::request_failed("'>' not supported between instances of 'int' and 'NoneType'")
}

fn question_text(question: &Value) -> Result<&str> {
    let type_name = match question {
        Value::String(text) => return Ok(text),
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.as_str().contains(['.', 'e', 'E']) => "float",
        Value::Number(_) => "int",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    };
    Err(ServiceError::request_failed(format!(
        "'{type_name}' object has no attribute 'strip'"
    )))
}

impl ChatLifecycle for DesktopChat {
    fn forget(&self, meeting_id: &str, directory: &Path) -> Result<()> {
        Ok(self.coordinator.forget(meeting_id, directory)?)
    }

    fn close(&self) -> Result<()> {
        Ok(self.coordinator.close()?)
    }
}
