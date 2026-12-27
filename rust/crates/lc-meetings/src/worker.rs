use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::{MeetingError, MeetingStore, MeetingSummary, Result, TranscriptEntry};

pub trait SummaryClient: Send + Sync {
    fn model(&self) -> &str;

    /// Clients that hold credentials redact them before worker errors are persisted.
    fn redact(&self, message: &str) -> String {
        message.to_owned()
    }

    fn summarize(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous_summary: &str,
    ) -> Result<String>;

    fn summarize_cancellable(
        &self,
        title: &str,
        entries: &[TranscriptEntry],
        previous_summary: &str,
        cancelled: &AtomicBool,
    ) -> Result<String> {
        if cancelled.load(Ordering::Acquire) {
            return Err(MeetingError::new("cancelled", "已取消"));
        }
        self.summarize(title, entries, previous_summary)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SummaryUpdate {
    Summary(MeetingSummary),
    Export(String),
    Busy(bool),
    Error(String),
}

pub type SummaryObserver = dyn Fn(SummaryUpdate) + Send + Sync;

pub struct SummaryWorkerOptions {
    pub interval: Duration,
    pub automatic: bool,
    pub max_chars: usize,
    pub clock: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl Default for SummaryWorkerOptions {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(300),
            automatic: true,
            max_chars: 12_000,
            clock: Arc::new(Instant::now),
        }
    }
}

pub struct SummaryWorker {
    shared: Arc<Shared>,
}

struct Shared {
    store: Arc<MeetingStore>,
    max_chars: usize,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    observer: Arc<SummaryObserver>,
    state: Mutex<State>,
    changed: Condvar,
    cancelled: AtomicBool,
}

struct State {
    client: Arc<dyn SummaryClient>,
    interval: Duration,
    automatic: bool,
    last_tick: Instant,
    closing: bool,
    requested: i64,
    inflight: i64,
    busy: bool,
    last_error: String,
    thread: Option<JoinHandle<()>>,
    started: bool,
    running: bool,
}

impl SummaryWorker {
    pub fn new(
        store: Arc<MeetingStore>,
        client: Arc<dyn SummaryClient>,
        options: SummaryWorkerOptions,
        observer: Arc<SummaryObserver>,
    ) -> Result<Self> {
        validate_interval(options.interval)?;
        let last_tick = (options.clock)();
        Ok(Self {
            shared: Arc::new(Shared {
                store,
                max_chars: options.max_chars.min(12_000),
                clock: options.clock,
                observer,
                changed: Condvar::new(),
                cancelled: AtomicBool::new(false),
                state: Mutex::new(State {
                    client,
                    interval: options.interval,
                    automatic: options.automatic,
                    last_tick,
                    closing: false,
                    requested: 0,
                    inflight: 0,
                    busy: false,
                    last_error: String::new(),
                    thread: None,
                    started: false,
                    running: false,
                }),
            }),
        })
    }

    pub fn configure(&self, interval: Duration, automatic: bool) -> Result<()> {
        validate_interval(interval)?;
        let mut state = self.shared.state.lock();
        state.interval = interval;
        state.automatic = automatic;
        state.last_tick = (self.shared.clock)();
        Ok(())
    }

    pub fn start(&self) -> Result<()> {
        let mut state = self.shared.state.lock();
        if state.started {
            return Err(MeetingError::request_failed(
                "threads can only be started once",
            ));
        }
        let shared = Arc::clone(&self.shared);
        let handle = thread::Builder::new()
            .name("meeting-summary".into())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| shared.run()));
                let mut state = shared.state.lock();
                state.requested = 0;
                state.inflight = 0;
                state.busy = false;
                state.running = false;
                shared.changed.notify_all();
            })
            .map_err(|_| MeetingError::request_failed("can't start new thread"))?;
        state.started = true;
        state.thread = Some(handle);
        state.running = true;
        Ok(())
    }

    pub fn set_client(&self, client: Arc<dyn SummaryClient>) {
        self.shared.state.lock().client = client;
    }

    pub fn resume_automatic(&self, interval: Duration) -> Result<bool> {
        validate_interval(interval)?;
        let mut state = self.shared.state.lock();
        if !state.running || self.shared.cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        state.closing = false;
        state.interval = interval;
        state.automatic = true;
        state.last_tick = (self.shared.clock)();
        self.shared.changed.notify_all();
        Ok(true)
    }

    pub fn running(&self) -> bool {
        self.shared.state.lock().running
    }

    pub fn is_busy(&self) -> bool {
        self.shared.state.lock().busy
    }

    pub fn is_pending(&self) -> bool {
        let state = self.shared.state.lock();
        state.busy || state.requested > 0 || state.inflight > 0
    }

    pub fn last_error(&self) -> String {
        self.shared.state.lock().last_error.clone()
    }

    pub fn request(&self) -> Result<bool> {
        let mut state = self.shared.state.lock();
        if self.shared.cancelled.load(Ordering::Acquire) || (state.closing && !state.running) {
            return Ok(false);
        }
        self.shared.enqueue(&mut state)
    }

    pub fn tick(&self) -> Result<bool> {
        self.shared.tick(&mut self.shared.state.lock())
    }

    pub fn close(&self, drain: bool) {
        let mut state = self.shared.state.lock();
        state.closing = true;
        let failure = if drain
            && (!state.started || state.running)
            && !self.shared.cancelled.load(Ordering::Acquire)
        {
            self.shared.enqueue(&mut state).err()
        } else {
            None
        };
        self.shared.changed.notify_all();
        drop(state);
        if let Some(error) = failure {
            self.shared.record_failure(&error, None);
        }
    }

    pub fn abandon(&self) {
        // Serialize cancellation with the final pre-commit check and transaction.
        let mut state = self.shared.state.lock();
        self.shared.cancelled.store(true, Ordering::Release);
        state.closing = true;
        state.requested = 0;
        self.shared.changed.notify_all();
    }

    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        let started = Instant::now();
        let mut state = self.shared.state.lock();
        if state
            .thread
            .as_ref()
            .is_some_and(|handle| handle.thread().id() == thread::current().id())
        {
            return false;
        }
        while state.running {
            if let Some(timeout) = timeout {
                let remaining = timeout.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return false;
                }
                self.shared.changed.wait_for(&mut state, remaining);
            } else {
                self.shared.changed.wait(&mut state);
            }
        }
        // The thread has finished work and released its state lock. Drop the lock
        // before joining so concurrent callers can still query the worker.
        let handle = state.thread.take();
        drop(state);
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        true
    }
}

impl Drop for SummaryWorker {
    fn drop(&mut self) {
        self.abandon();
    }
}

fn validate_interval(interval: Duration) -> Result<()> {
    if interval.is_zero() {
        return Err(MeetingError::request_failed("总结间隔必须为有限正数"));
    }
    Ok(())
}

impl Shared {
    fn enqueue(&self, state: &mut State) -> Result<bool> {
        let target = self.store.last_entry()?;
        if target <= self.store.metadata()?.summary_cursor {
            return Ok(false);
        }
        if target > state.inflight {
            state.requested = state.requested.max(target);
            self.changed.notify_all();
        }
        Ok(true)
    }

    fn tick(&self, state: &mut State) -> Result<bool> {
        if state.closing || !state.automatic {
            return Ok(false);
        }
        let now = (self.clock)();
        if now.saturating_duration_since(state.last_tick) < state.interval {
            return Ok(false);
        }
        state.last_tick = now;
        self.enqueue(state)
    }

    fn run(&self) {
        loop {
            let mut state = self.state.lock();
            if state.requested == 0 {
                if state.closing {
                    // Stop accepting explicit requests before releasing the lock.
                    state.running = false;
                    self.changed.notify_all();
                    return;
                }
                self.changed
                    .wait_for(&mut state, Duration::from_millis(200));
            }
            let tick = self.tick(&mut state);
            let target = std::mem::take(&mut state.requested);
            state.inflight = target;
            let client = Arc::clone(&state.client);
            drop(state);
            if let Err(error) = tick {
                self.record_failure(&error, None);
            }
            if target != 0 {
                self.run_task(target, client.as_ref());
            }
        }
    }

    fn run_task(&self, target: i64, client: &dyn SummaryClient) {
        let mut started = false;
        let task = catch_unwind(AssertUnwindSafe(|| {
            if let Err(error) = self.process_batches(target, client, &mut started) {
                self.record_failure(&error, Some(client));
            }
        }));
        if task.is_err() {
            // A panic payload may contain private data. Use a safe error and avoid
            // reentering the faulty client, including its redact implementation.
            self.record_failure(
                &MeetingError::request_failed("总结任务执行失败，请重试"),
                None,
            );
        }
        {
            let mut state = self.state.lock();
            state.inflight = 0;
            state.busy = false;
        }
        if started {
            self.notify(SummaryUpdate::Busy(false));
        }
    }

    fn process_batches(
        &self,
        target: i64,
        client: &dyn SummaryClient,
        started: &mut bool,
    ) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) || target <= self.store.metadata()?.summary_cursor
        {
            return Ok(());
        }
        self.state.lock().busy = true;
        *started = true;
        self.notify(SummaryUpdate::Busy(true));
        while !self.cancelled.load(Ordering::Acquire) {
            let batch = self.store.pending_batch(target, self.max_chars)?;
            if batch.is_empty() {
                break;
            }
            let previous = self.store.last_summary()?;
            let title = self.store.metadata()?.title;
            let text = client.summarize_cancellable(
                &title,
                &batch,
                previous
                    .as_ref()
                    .map_or("", |summary| summary.text.as_str()),
                &self.cancelled,
            )?;
            let model = client.model();
            let summary = {
                let mut state = self.state.lock();
                if self.cancelled.load(Ordering::Acquire) {
                    return Ok(());
                }
                let summary = self.store.save_summary(&batch, &text, model)?;
                state.last_error.clear();
                summary
            };
            self.notify(SummaryUpdate::Summary(summary));
            self.notify(SummaryUpdate::Export(
                client.redact(&self.store.export_error()),
            ));
        }
        Ok(())
    }

    fn record_failure(&self, error: &MeetingError, client: Option<&dyn SummaryClient>) {
        if error.code == "cancelled" {
            return;
        }
        let message = client.map_or_else(
            || error.message.clone(),
            |client| client.redact(&error.message),
        );
        {
            let mut state = self.state.lock();
            if self.cancelled.load(Ordering::Acquire) {
                return;
            }
            let _ = self.store.record_summary_error(&message);
            state.last_error = message.clone();
        }
        self.notify(SummaryUpdate::Error(message));
    }

    fn notify(&self, update: SummaryUpdate) {
        let _ = catch_unwind(AssertUnwindSafe(|| (self.observer)(update)));
    }
}
