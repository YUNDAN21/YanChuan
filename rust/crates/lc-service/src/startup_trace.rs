//! Per-attempt startup timing and append-only diagnostics.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::{SecondsFormat, Timelike, Utc};
use lc_asr_core::{StartupEvent, StartupObserver, StartupState};
use lc_pycompat::{JsonOptions, json_dumps, round_ndigits};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::windows_newlines;
use crate::events::diagnostic;
use crate::{Result, ServiceError};

pub const LOG_LIMIT_BYTES: u64 = 2 * 1024 * 1024;
pub const STAGE_LABELS: &[(&str, &str)] = &[
    ("startup_total", "启动字幕"),
    ("runtime_setup", "装配运行环境"),
    ("capture_import", "导入采集依赖"),
    ("recognizer_import", "导入识别接口"),
    ("segmentation_prepare", "准备分段模型"),
    ("endpoint_import", "导入检测接口"),
    ("vad_prepare", "加载 Silero"),
    ("endpoint_prepare", "加载 Smart Turn"),
    ("recognizer_prepare", "准备识别模型"),
    ("recognizer_queue", "等待识别资源"),
    ("engine_load", "加载识别模型"),
    ("native_model_validate", "校验 GGUF 格式"),
    ("native_library", "加载原生运行库"),
    ("native_weights", "将模型装入设备"),
    ("native_model", "复用原生模型"),
    ("warmup", "首次推理预热"),
    ("stream_setup", "创建字幕会话"),
    ("audio_start", "打开音频设备"),
];

pub fn rotate_log(path: &Path, limit: u64) {
    if fs::metadata(path).is_ok_and(|info| info.is_file() && info.len() > limit) {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let _ = fs::rename(path, rotated);
    }
}

pub fn progress_payload(event: &StartupEvent) -> Result<Value> {
    if !event.seconds.is_finite() {
        return Err(ServiceError::request_failed(
            "Out of range float values are not JSON compliant",
        ));
    }
    Ok(json!({"stage": event.stage, "state": event.state, "seconds": event.seconds}))
}

pub struct StartupTrace<'a> {
    path: PathBuf,
    observer: Box<StartupObserver<'a>>,
    id: String,
    started: Instant,
    state: Mutex<TraceState>,
}

#[derive(Default)]
struct TraceState {
    finished: bool,
    publishing: bool,
    pending: VecDeque<StartupEvent>,
}

impl<'a> StartupTrace<'a> {
    pub fn new(
        path: impl Into<PathBuf>,
        observer: impl Fn(StartupEvent) + Send + Sync + 'a,
    ) -> Self {
        let path = path.into();
        rotate_log(&path, LOG_LIMIT_BYTES);
        let trace = Self {
            path,
            observer: Box::new(observer),
            id: Uuid::new_v4().simple().to_string(),
            started: Instant::now(),
            state: Mutex::new(TraceState::default()),
        };
        trace.emit(StartupEvent {
            stage: "startup_total".into(),
            state: StartupState::Started,
            seconds: 0.0,
        });
        trace
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Publish immediately or queue behind an observer already delivering progress.
    pub fn emit(&self, event: StartupEvent) {
        self.enqueue(event, false);
    }

    /// Commit the terminal state once. An active publisher drains its queued event.
    pub fn finish(&self, state: StartupState) {
        self.enqueue(
            StartupEvent {
                stage: "startup_total".into(),
                state,
                seconds: self.elapsed(),
            },
            true,
        );
    }

    fn enqueue(&self, event: StartupEvent, terminal: bool) {
        {
            let mut state = self.state.lock();
            if state.finished && (terminal || event.stage != "startup_total") {
                return;
            }
            state.finished |= terminal;
            state.pending.push_back(event);
            if state.publishing {
                return;
            }
            state.publishing = true;
        }
        // Keep accepted events in order even when another caller finishes the
        // trace while the observer is busy. Only the queue is locked.
        loop {
            let event = {
                let mut state = self.state.lock();
                let Some(event) = state.pending.pop_front() else {
                    state.publishing = false;
                    return;
                };
                event
            };
            self.publish(event);
        }
    }

    pub fn state_handler<'b>(&'b self, target: impl Fn(&str) + 'b) -> impl Fn(&str) + 'b {
        move |state| {
            if state == "recording" {
                self.finish(StartupState::Completed);
            }
            target(state);
        }
    }

    fn elapsed(&self) -> f64 {
        round_ndigits(self.started.elapsed().as_secs_f64(), 4)
    }

    fn publish(&self, mut event: StartupEvent) {
        if !event.seconds.is_finite() {
            diagnostic(
                "WARNING",
                "startup_trace",
                format_args!("invalid startup timing"),
            );
            return;
        }
        event.seconds = round_ndigits(event.seconds, 4);
        let now = Utc::now();
        let format = if now.nanosecond() / 1000 == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        };
        let elapsed = self.elapsed();
        let record = json!({
            "attempt": self.id,
            "timestamp": now.to_rfc3339_opts(format, false),
            "elapsed_seconds": elapsed,
            "stage": event.stage,
            "state": event.state,
            "seconds": event.seconds
        });
        let state = record["state"].as_str().expect("startup state is a string");
        diagnostic(
            "INFO",
            "startup_trace",
            format_args!(
                "startup {} {} {:.4}s (elapsed {:.4}s) [{}]",
                event.stage, state, event.seconds, elapsed, self.id
            ),
        );
        if self.append(&record).is_err() {
            diagnostic(
                "ERROR",
                "startup_trace",
                format_args!("Cannot write startup timing log"),
            );
        }
        if catch_unwind(AssertUnwindSafe(|| (self.observer)(event))).is_err() {
            diagnostic(
                "ERROR",
                "startup_trace",
                format_args!("startup observer panicked"),
            );
        }
    }

    fn append(&self, record: &Value) -> io::Result<()> {
        let mut line = json_dumps(
            record,
            JsonOptions {
                ensure_ascii: false,
                allow_nan: false,
                ..JsonOptions::default()
            },
        )
        .map_err(io::Error::other)?;
        line.push('\n');
        if let Some(parent) = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(windows_newlines(line).as_bytes())
    }
}
