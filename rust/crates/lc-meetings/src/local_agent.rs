use std::env;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use lc_pycompat::{JsonOptions, json_dumps, strip};
use serde_json::json;

use crate::agent_process::{
    AgentCancellationScope, AgentProcessRequest, AgentProcessSpawner, cancelled, run_process,
    summary_error, valid_executable,
};
use crate::agent_wire::{CODEX_APP_SERVER, agy_answer, codex_answer};
use crate::chat::{ChatClient, ChatMessageInput};
use crate::prompts::summary_input;
use crate::worker::SummaryClient;
use crate::{MeetingError, Result, TranscriptEntry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAgentSettings {
    pub agent: String,
    pub executable: String,
    pub model: String,
    pub system_prompt: String,
    pub reasoning_effort: String,
    pub timeout: Duration,
}

impl LocalAgentSettings {
    pub fn validate(&self) -> Result<()> {
        let label = self.label()?;
        if !matches!(
            self.reasoning_effort.as_str(),
            "default" | "none" | "low" | "medium" | "high" | "xhigh" | "max"
        ) || (self.agent == "agy" && self.reasoning_effort == "none")
        {
            return Err(MeetingError::request_failed(format!(
                "{label} 不支持所选思考强度"
            )));
        }
        if strip(&self.model).starts_with('-')
            || self.model.contains('\0')
            || self.executable.contains('\0')
        {
            return Err(MeetingError::request_failed("本地 Agent 路径或模型无效"));
        }
        if strip(&self.system_prompt).is_empty() || self.timeout.is_zero() {
            return Err(MeetingError::request_failed(
                "本地 Agent 需要有效的提示词和超时时间",
            ));
        }
        Ok(())
    }

    pub(crate) fn label(&self) -> Result<&'static str> {
        match self.agent.as_str() {
            "codex" => Ok("Codex"),
            "agy" => Ok("Antigravity (agy)"),
            _ => Err(MeetingError::request_failed("不支持的本地 Agent")),
        }
    }
}

pub fn find_executable(settings: &LocalAgentSettings) -> Result<PathBuf> {
    settings.validate()?;
    let name = format!("{}{}", settings.agent, env::consts::EXE_SUFFIX);
    let requested = strip(&settings.executable);
    if !requested.is_empty() {
        if let Some(path) = expand_user(requested).filter(|path| valid_executable(path)) {
            return Ok(path);
        }
        return Err(summary_error(format!("请选择有效的 {name} 完整路径")));
    }
    if let Some(path) = search_path(&name).filter(|path| valid_executable(path)) {
        return Ok(path);
    }
    if cfg!(windows) {
        let fallback = if settings.agent == "agy" {
            env::var_os("LOCALAPPDATA")
                .filter(|value| !value.is_empty())
                .map(|local| PathBuf::from(local).join(r"agy\bin\agy.exe"))
                .filter(|path| valid_executable(path))
        } else {
            env::var_os("APPDATA")
                .filter(|value| !value.is_empty())
                .and_then(|roaming| {
                    let npm = PathBuf::from(roaming).join(r"npm\node_modules\@openai\codex");
                    let dist = r"vendor\x86_64-pc-windows-msvc\bin\codex.exe";
                    [
                        npm.join(dist),
                        npm.join(r"node_modules\@openai\codex-win32-x64").join(dist),
                    ]
                    .into_iter()
                    .find(|path| valid_executable(path))
                })
        };
        if let Some(path) = fallback {
            return Ok(path.components().collect());
        }
    }
    Err(summary_error(format!(
        "未找到 {name}，请在 AI 配置中填写命令行程序路径"
    )))
}

fn expand_user(requested: &str) -> Option<PathBuf> {
    let requested = if cfg!(windows) {
        requested.replace('/', "\\")
    } else {
        requested.to_owned()
    };
    if !requested.starts_with('~') {
        return Some(Path::new(&requested).components().collect());
    }
    let separator = if cfg!(windows) { '\\' } else { '/' };
    let (user, rest) = requested.split_once(separator).unwrap_or((&requested, ""));
    let mut home = if cfg!(windows) {
        let profile = env::var_os("USERPROFILE").or_else(|| {
            let home = env::var_os("HOMEPATH")?;
            let drive = PathBuf::from(env::var_os("HOMEDRIVE").unwrap_or_default());
            Some(drive.join(home).into_os_string())
        })?;
        PathBuf::from(profile)
    } else {
        PathBuf::from(env::var_os("HOME")?)
    };
    if user != "~" {
        let user = &user[1..];
        if !cfg!(windows) {
            return None;
        }
        // ntpath.expanduser only guesses a sibling profile if the current profile matches USERNAME.
        if env::var("USERNAME").ok().as_deref() != Some(user) {
            let current = env::var_os("USERNAME")?;
            if home.file_name()? != current {
                return None;
            }
            home = home.parent()?.join(user);
        }
    }
    if !rest.is_empty() {
        // Concatenate so an extra separator in "~/..." cannot replace the home directory.
        let mut joined = home.into_os_string();
        joined.push(separator.to_string());
        joined.push(rest.trim_start_matches(separator));
        home = PathBuf::from(joined);
    }
    Some(home.components().collect())
}

#[cfg(windows)]
fn search_path(name: &str) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let path = env::var_os("PATH").unwrap_or_else(|| r".;C:\bin".into());
    if path.is_empty() {
        return None;
    }
    let path: Vec<_> = path.encode_wide().collect();
    let directories = path
        .split(|&ch| ch == b';' as u16)
        .map(|part| PathBuf::from(OsString::from_wide(part)));
    // Python 3.12's shutil.which asks NeedCurrentDirectoryForExePathW for a bare executable name.
    let current = env::var_os("NoDefaultCurrentDirectoryInExePath")
        .is_none()
        .then(|| PathBuf::from("."));
    let extensions = env::var("PATHEXT")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD;.VBS;.JS;.WS;.MSC".to_owned());
    let extensions = extensions
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(|ext| ext.trim_end_matches('.'))
        .collect::<Vec<_>>();
    let mut names = Vec::new();
    if extensions.iter().any(|ext| {
        name.to_ascii_uppercase()
            .ends_with(&ext.to_ascii_uppercase())
    }) {
        names.push(name.to_owned());
    }
    names.extend(extensions.into_iter().map(|ext| format!("{name}{ext}")));
    current.into_iter().chain(directories).find_map(|dir| {
        names
            .iter()
            .map(|file| dir.join(file))
            .find(|path| valid_executable(path))
    })
}

#[cfg(not(windows))]
fn search_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    if path.is_empty() {
        return None;
    }
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

pub fn local_agent_version(
    settings: &LocalAgentSettings,
    spawner: &dyn AgentProcessSpawner,
    cancellation: Arc<dyn AgentCancellationScope>,
) -> Result<String> {
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let request = AgentProcessRequest {
        executable: find_executable(settings)?,
        arguments: vec!["--version".into()],
        label: settings.label()?.into(),
        timeout: Duration::from_secs(10),
    };
    run_process(spawner, &request, cancellation, |pipe| {
        pipe.close_input()?;
        let mut version = None;
        while let Some(line) = pipe.read_line()? {
            if version.is_none() {
                version = version_match(&line).map(str::to_owned);
            }
        }
        if pipe.wait()? == 0
            && let Some(version) = version
        {
            return Ok(version);
        }
        Err(summary_error(format!(
            "无法读取 {} 版本，请检查所选命令行程序",
            pipe.label()
        )))
    })
}

// Python: rb"\b\d+\.\d+\.\d+(?:[-+][a-zA-Z0-9.-]+)?\b".
fn version_match(line: &[u8]) -> Option<&str> {
    fn word(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || byte == b'_'
    }
    fn digit_end(line: &[u8], start: usize) -> Option<usize> {
        let len = line
            .get(start..)?
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        (len != 0).then_some(start + len)
    }
    fn end_of_core(line: &[u8], start: usize) -> Option<usize> {
        let major = digit_end(line, start)?;
        if line.get(major) != Some(&b'.') {
            return None;
        }
        let minor = digit_end(line, major + 1)?;
        if line.get(minor) != Some(&b'.') {
            return None;
        }
        digit_end(line, minor + 1)
    }
    let boundary =
        |index: usize| word(line[index - 1]) != line.get(index).copied().is_some_and(word);
    for (start, byte) in line.iter().enumerate() {
        if !byte.is_ascii_digit() || (start != 0 && word(line[start - 1])) {
            continue;
        }
        let Some(core) = end_of_core(line, start) else {
            continue;
        };
        if matches!(line.get(core), Some(b'-' | b'+')) {
            let suffix = line[core + 1..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
                .count();
            if let Some(end) = (core + 2..=core + 1 + suffix)
                .rev()
                .find(|&end| boundary(end))
            {
                return std::str::from_utf8(&line[start..end]).ok();
            }
        }
        if boundary(core) {
            return std::str::from_utf8(&line[start..core]).ok();
        }
    }
    None
}

fn agy_options(settings: &LocalAgentSettings) -> Vec<String> {
    let denied = [
        "read_file(*)",
        "write_file(*)",
        "read_url(*)",
        "execute_url(*)",
        "command(*)",
        "mcp(*)",
    ];
    let overrides = json!({
        "agentMode": "",
        "toolPermission": "strict",
        "permissions": {"deny": denied}
    });
    let seconds =
        u128::from(settings.timeout.as_secs()) + u128::from(settings.timeout.subsec_nanos() != 0);
    let mut command = [
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--disable-slash-commands",
        "--settings",
    ]
    .map(str::to_owned)
    .to_vec();
    command.push(json_dumps(&overrides, JsonOptions::default()).expect("static agy options"));
    command.push("--print-timeout".to_owned());
    command.push(format!("{seconds}s"));
    let model = strip(&settings.model);
    if !model.is_empty() {
        command.push(format!("--model={model}"));
    }
    if settings.reasoning_effort != "default" {
        command.push(format!("--effort={}", settings.reasoning_effort));
    }
    command
}

pub struct LocalAgentClient {
    settings: LocalAgentSettings,
    spawner: Arc<dyn AgentProcessSpawner>,
    label: &'static str,
}

impl LocalAgentClient {
    pub fn new(
        settings: LocalAgentSettings,
        spawner: Arc<dyn AgentProcessSpawner>,
    ) -> Result<Self> {
        settings.validate()?;
        let label = settings.label()?;
        Ok(Self {
            settings,
            spawner,
            label,
        })
    }

    pub fn generate(&self, content: &str) -> Result<String> {
        self.chat(&[user_message(content.to_owned())])
    }

    fn reply(
        &self,
        messages: &[ChatMessageInput],
        scope: Arc<dyn AgentCancellationScope>,
        emit: &mut dyn FnMut(&str),
        request_id: &str,
    ) -> Result<String> {
        if scope.is_cancelled() {
            return Err(cancelled());
        }
        let settings = &self.settings;
        let messages = json!(messages);
        let json = json_dumps(
            &messages,
            JsonOptions {
                ensure_ascii: false,
                ..JsonOptions::default()
            },
        )
        .map_err(|_| summary_error(format!("{} 请求处理失败，请查看诊断日志", self.label)))?;
        let prompt = format!(
            "{}\n\n以下是言川提供的 JSON 对话，最后一条 user 消息为本次输入。直接返回任务要求的结果。\n{json}",
            settings.system_prompt
        );
        let is_codex = settings.agent == "codex";
        let request = AgentProcessRequest {
            executable: find_executable(settings)?,
            arguments: if is_codex {
                CODEX_APP_SERVER
                    .iter()
                    .map(|arg| (*arg).to_owned())
                    .collect()
            } else {
                agy_options(settings)
            },
            label: self.label.into(),
            timeout: settings.timeout,
        };
        let started = Instant::now();
        let provider = &settings.agent;
        let request_id = diagnostic_id(request_id);
        diagnostic(format_args!(
            "agent started provider={provider} request={request_id} timeout={:.1}s effort={} input_chars={}",
            settings.timeout.as_secs_f64(),
            settings.reasoning_effort,
            prompt.chars().count()
        ));
        let mut first_text = None;
        let mut deltas = 0;
        let answer = run_process(self.spawner.as_ref(), &request, scope, |pipe| {
            let mut forward = |delta: &str| {
                deltas += 1;
                if first_text.is_none() {
                    let elapsed = started.elapsed().as_secs_f64();
                    first_text = Some(elapsed);
                    diagnostic(format_args!(
                        "agent first text provider={provider} request={request_id} elapsed={elapsed:.3}s"
                    ));
                }
                emit(delta);
            };
            if is_codex {
                codex_answer(pipe, settings, &prompt, &mut forward)
            } else {
                agy_answer(pipe, &prompt, &mut forward)
            }
        });
        let result = match &answer {
            Ok(_) => "completed",
            Err(error) if error.code == "cancelled" => "cancelled",
            Err(_) => "failed",
        };
        let first_text = first_text.map_or_else(|| "none".to_owned(), |time| format!("{time:.3}s"));
        let output_chars = answer.as_ref().map_or(0, |text| text.chars().count());
        diagnostic(format_args!(
            "agent ended provider={provider} request={request_id} result={result} elapsed={:.3}s first_text={first_text} deltas={deltas} output_chars={output_chars}",
            started.elapsed().as_secs_f64()
        ));
        answer
    }
}

fn diagnostic(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

fn diagnostic_id(request_id: &str) -> std::borrow::Cow<'_, str> {
    // Coordinator IDs are UUID hex. Numbered IDs support local callers and tests.
    if (request_id.len() == 32 && request_id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        || request_id.strip_prefix('r').is_some_and(|digits| {
            !digits.is_empty()
                && digits.len() <= 8
                && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        request_id.into()
    } else {
        uuid::Uuid::new_v4().simple().to_string().into()
    }
}

fn user_message(content: String) -> ChatMessageInput {
    ChatMessageInput {
        role: "user".into(),
        content,
    }
}

impl SummaryClient for LocalAgentClient {
    fn model(&self) -> &str {
        let model = strip(&self.settings.model);
        if model.is_empty() { self.label } else { model }
    }

    fn summarize(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous_summary: &str,
    ) -> Result<String> {
        self.generate(&summary_input(title, entries, previous_summary))
    }

    fn summarize_cancellable(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous_summary: &str,
        cancel: &AtomicBool,
    ) -> Result<String> {
        self.stream_chat(
            &[user_message(summary_input(
                title,
                entries,
                previous_summary,
            ))],
            cancel,
            None,
            "",
        )
    }
}

impl ChatClient for LocalAgentClient {
    fn model(&self) -> &str {
        SummaryClient::model(self)
    }

    fn chat(&self, messages: &[ChatMessageInput]) -> Result<String> {
        self.reply(messages, self.spawner.cancellation_scope(), &mut |_| {}, "")
    }

    fn stream_chat(
        &self,
        messages: &[ChatMessageInput],
        cancel: &AtomicBool,
        mut on_delta: Option<&mut dyn FnMut(&str)>,
        request_id: &str,
    ) -> Result<String> {
        if cancel.load(Ordering::Acquire) {
            return Err(cancelled());
        }
        let scope = self.spawner.cancellation_scope();
        // The frozen client boundary lends an AtomicBool. The scoped watcher can
        // observe it while the calling thread is waiting on the injected transport.
        thread::scope(|threads| {
            let (finished, stop) = mpsc::channel::<()>();
            let active = Arc::clone(&scope);
            thread::Builder::new()
                .name("meeting-agent-cancel".into())
                .spawn_scoped(threads, move || {
                    while !active.is_cancelled() {
                        if cancel.load(Ordering::Acquire) {
                            let _ = catch_unwind(AssertUnwindSafe(|| active.cancel()));
                            break;
                        }
                        if stop.recv_timeout(Duration::from_millis(20))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            break;
                        }
                    }
                })
                .map_err(|_| {
                    summary_error(format!("{} 请求处理失败，请查看诊断日志", self.label))
                })?;
            let answer = self.reply(
                messages,
                scope,
                &mut |delta| {
                    if !cancel.load(Ordering::Acquire)
                        && let Some(emit) = on_delta.as_mut()
                    {
                        emit(delta);
                    }
                },
                request_id,
            );
            drop(finished);
            if cancel.load(Ordering::Acquire) {
                Err(cancelled())
            } else {
                answer
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::version_match;

    #[test]
    fn version_matches_python_byte_regex() {
        // Expected spans from Python re.search, including greedy suffix backtracking.
        for (input, expected) in [
            (&b"prefix v1.2.3 and 4.5.6"[..], Some("4.5.6")),
            (b"1.2.3-alpha.2+build", Some("1.2.3-alpha.2")),
            (b"1.2.3+build.01...", Some("1.2.3+build.01")),
            (b"1.2.3-foo-_", Some("1.2.3-foo-")),
            (b"1.2.3-foo_", Some("1.2.3")),
            (b"1.2.3-rc_1", Some("1.2.3")),
            (b"\xff01.02.3.\xfe", Some("01.02.3")),
            (b"_123.4.5x", None),
            (
                b"99999999999999999999.2.3",
                Some("99999999999999999999.2.3"),
            ),
        ] {
            assert_eq!(version_match(input), expected, "{input:?}");
        }
    }
}
