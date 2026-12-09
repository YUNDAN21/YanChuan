use lc_pycompat::{JsonOptions, json_dumps, strip};
use serde_json::{Value, json};

use crate::agent_process::{AgentProcess, MAX_LINE_BYTES, summary_error};
use crate::http_transport::USER_AGENT;
use crate::local_agent::LocalAgentSettings;
use crate::{MeetingError, Result};

pub(crate) const CODEX_APP_SERVER: &[&str] = &[
    "app-server",
    "--listen",
    "stdio://",
    "-c",
    r#"web_search="disabled""#,
    "--disable",
    "shell_tool",
    "--disable",
    "unified_exec",
    "--disable",
    "hooks",
    "--disable",
    "plugins",
    "--disable",
    "apps",
    "--disable",
    "browser_use",
    "--disable",
    "computer_use",
    "--disable",
    "multi_agent",
    "--disable",
    "multi_agent_v2",
    "--disable",
    "image_generation",
    "--disable",
    "memories",
];

pub struct CodexRpc<'a> {
    process: &'a mut dyn AgentProcess,
    request_id: u64,
}

impl CodexRpc<'_> {
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        mut queued: Option<&mut Vec<Value>>,
    ) -> Result<Value> {
        self.request_id += 1;
        send(
            self.process,
            json!({"id": self.request_id, "method": method, "params": params}),
        )?;
        while let Some(event) = self.notification()? {
            let id = &event["id"];
            // Python compares JSON booleans and numbers by numeric value.
            if id.as_u64() == Some(self.request_id)
                || id.as_f64() == Some(self.request_id as f64)
                || (self.request_id == 1 && id == &Value::Bool(true))
            {
                if let Some(result) = event.get("result") {
                    return Ok(if result.is_object() {
                        result.clone()
                    } else {
                        json!({})
                    });
                }
                return Err(self.failure(&event["error"], &format!("rpc_{method}")));
            }
            if let Some(queue) = queued.as_deref_mut() {
                queue.push(event);
            }
        }
        Err(self.failure(&Value::Null, "early_exit"))
    }

    pub(crate) fn read_config(&mut self) -> Result<Value> {
        let params = json!({"cwd": self.process.directory().to_string_lossy()});
        self.call("config/read", params, None)
    }

    fn notification(&mut self) -> Result<Option<Value>> {
        let event = next_event(self.process)?;
        if event
            .as_ref()
            .is_some_and(|value| value.get("id").is_some() && value.get("method").is_some())
        {
            return Err(self.failure(&Value::Null, "unexpected_server_request"));
        }
        Ok(event)
    }

    fn failure(&self, detail: &Value, reason: &str) -> MeetingError {
        failure(self.process, detail, reason)
    }
}

pub fn initialize_codex(process: &mut dyn AgentProcess) -> Result<CodexRpc<'_>> {
    let mut rpc = CodexRpc {
        process,
        request_id: 0,
    };
    let version = USER_AGENT.strip_prefix("YanChuan/").unwrap_or(USER_AGENT);
    rpc.call(
        "initialize",
        json!({"clientInfo": {"name": "yanchuan", "version": version}}),
        None,
    )?;
    send(rpc.process, json!({"method": "initialized", "params": {}}))?;
    Ok(rpc)
}

pub fn agy_answer(
    process: &mut dyn AgentProcess,
    prompt: &str,
    emit: &mut dyn FnMut(&str),
) -> Result<String> {
    send(
        process,
        json!({"event": "user", "message": {"content": prompt}}),
    )?;
    process.close_input()?;
    let mut result = Value::Null;
    while let Some(mut event) = next_event(process)? {
        match event["event"].as_str() {
            Some("step_update") => {
                let step = &event["step_update"];
                if step["step_type"] == "agent_response" {
                    emit_delta(&step["text_delta"], emit);
                }
            }
            Some("result") => result = event["result"].take(),
            _ => {}
        }
    }
    let code = process.wait()?;
    if code == 0 && result["status"] == "SUCCESS" {
        return answer_text(process.label(), &result["response"]);
    }
    Err(failure(
        process,
        &result["error"],
        if code == 0 { "invalid_result" } else { "exit" },
    ))
}

pub fn codex_answer(
    process: &mut dyn AgentProcess,
    settings: &LocalAgentSettings,
    prompt: &str,
    emit: &mut dyn FnMut(&str),
) -> Result<String> {
    let mut rpc = initialize_codex(process)?;
    // Codex merges overlay tables. Disable each configured server explicitly.
    let effective = rpc.read_config()?;
    let mut servers = serde_json::Map::new();
    if let Some(configured) = effective["config"]["mcp_servers"].as_object() {
        for name in configured.keys() {
            servers.insert(name.clone(), json!({"enabled": false}));
        }
    }
    let mut start = json!({
        "cwd": rpc.process.directory().to_string_lossy(),
        "approvalPolicy": "never",
        "sandbox": "read-only",
        "ephemeral": true,
        "modelProvider": "openai",
        "baseInstructions": "You are a meeting assistant. Answer using the supplied text only.",
        "config": {"mcp_servers": servers}
    });
    let model = strip(&settings.model);
    if !model.is_empty() {
        start["model"] = json!(model);
    }
    let thread = rpc.call("thread/start", start, None)?;
    let thread_id = &thread["thread"]["id"];
    if !has_id(thread_id) || thread["thread"]["ephemeral"] != Value::Bool(true) {
        return Err(rpc.failure(&Value::Null, "thread"));
    }

    let mut params = json!({"threadId": thread_id, "input": [{"type": "text", "text": prompt}]});
    if settings.reasoning_effort != "default" {
        params["effort"] = json!(settings.reasoning_effort);
    }
    let mut queued = Vec::new();
    let turn = rpc.call("turn/start", params, Some(&mut queued))?;
    let turn_id = &turn["turn"]["id"];
    if !has_id(turn_id) {
        return Err(rpc.failure(&Value::Null, "turn"));
    }
    let mut queued = queued.into_iter();
    let mut answer = Value::Null;
    let mut preview_id = Value::Null;
    loop {
        let mut event = match queued.next() {
            Some(event) => event,
            None => match rpc.notification()? {
                Some(event) => event,
                None => return Err(rpc.failure(&Value::Null, "early_exit")),
            },
        };
        let mut payload = event["params"].take();
        if &payload["threadId"] != thread_id {
            continue;
        }
        let method = event["method"].as_str();
        let completed = &payload["turn"];
        if method == Some("turn/completed") && &completed["id"] == turn_id {
            if completed["status"] == "completed" {
                return answer_text(rpc.process.label(), &answer);
            }
            return Err(rpc.failure(&completed["error"], "turn_failed"));
        }
        if &payload["turnId"] != turn_id {
            continue;
        }
        match method {
            Some("item/started" | "item/completed") => {
                let mut item = payload["item"].take();
                if item["type"] != "agentMessage" || item["phase"] == "commentary" {
                    continue;
                }
                if method == Some("item/completed") {
                    answer = item["text"].take();
                } else if preview_id.is_null() {
                    preview_id = item["id"].take();
                }
            }
            Some("item/agentMessage/delta")
                if has_id(&preview_id) && preview_id == payload["itemId"] =>
            {
                emit_delta(&payload["delta"], emit);
            }
            _ => {}
        }
    }
}

fn has_id(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn next_event(process: &mut dyn AgentProcess) -> Result<Option<Value>> {
    while let Some(line) = process.read_line()? {
        if line.len() > MAX_LINE_BYTES {
            return Err(summary_error(format!("{} 返回的事件过大", process.label())));
        }
        let bytes = line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&line);
        if let Ok(value) = serde_json::from_slice::<Value>(bytes)
            && value.is_object()
        {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn send(process: &mut dyn AgentProcess, value: Value) -> Result<()> {
    let mut frame = json_dumps(
        &value,
        JsonOptions {
            ensure_ascii: false,
            ..JsonOptions::default()
        },
    )
    .map_err(|_| summary_error(format!("{} 请求处理失败，请查看诊断日志", process.label())))?;
    frame.push('\n');
    process.send(frame.as_bytes())
}

fn emit_delta(value: &Value, emit: &mut dyn FnMut(&str)) {
    if let Some(text) = value.as_str().filter(|text| !text.is_empty()) {
        emit(text);
    }
}

fn answer_text(label: &str, value: &Value) -> Result<String> {
    value
        .as_str()
        .map(strip)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| summary_error(format!("{label} 未返回有效正文，请重试")))
}

fn failure(process: &dyn AgentProcess, detail: &Value, reason: &str) -> MeetingError {
    let mut diagnostic = match detail {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        _ => detail.to_string(),
    };
    diagnostic.push_str(&String::from_utf8_lossy(&process.stderr_tail()));
    agent_failure(process.label(), &diagnostic, reason)
}

pub fn agent_failure(label: &str, diagnostic: &str, reason: &str) -> MeetingError {
    failure_parts(label, diagnostic, reason).1
}

fn failure_parts<'a>(label: &str, diagnostic: &str, reason: &'a str) -> (&'a str, MeetingError) {
    // Provider diagnostics can contain private data. Classify locally and expose only safe text.
    let diagnostic = diagnostic.to_ascii_lowercase();
    let (classification, message) = if [
        "authentication required",
        "not logged in",
        "401 unauthorized",
    ]
    .iter()
    .any(|phrase| diagnostic.contains(phrase))
    {
        ("auth", format!("请先在 {label} 命令行中登录，再重试"))
    } else if [
        "rate limit",
        "usage limit",
        "429 too many requests",
        "resource_exhausted",
    ]
    .iter()
    .any(|phrase| diagnostic.contains(phrase))
    {
        (
            "rate_limit",
            format!("{label} 已达到用量或速率限制，请稍后重试"),
        )
    } else if diagnostic.contains("timed out") || diagnostic.contains("deadline exceeded") {
        ("timeout", format!("{label} 等待超时，请重试"))
    } else {
        (
            reason,
            format!("{label} 未返回有效结果，请检查命令行登录与模型配置后重试"),
        )
    };
    (classification, summary_error(message))
}

#[cfg(test)]
mod tests {
    use super::failure_parts;

    #[test]
    fn failure_classification_matches_python_and_keeps_diagnostics_private() {
        for (detail, reason, expected) in [
            ("private 401 UNAUTHORIZED", "rpc", "auth"),
            ("private RESOURCE_EXHAUSTED", "exit", "rate_limit"),
            ("private DEADLINE EXCEEDED", "pipe", "timeout"),
            ("private", "early_exit", "early_exit"),
        ] {
            let (category, error) = failure_parts("fixture", detail, reason);
            assert_eq!(category, expected);
            assert_eq!(error.code, "summary_error");
            assert!(!error.message.contains("private"));
        }
    }
}
