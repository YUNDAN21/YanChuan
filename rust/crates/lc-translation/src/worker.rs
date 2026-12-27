use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use lc_pycompat::strip;
use parking_lot::{Condvar, Mutex};

use crate::{
    TranslationObserver, TranslationResult, TranslationUnit, TranslationWorkerOptions, Translator,
};

const CACHE_LIMIT: usize = 512;
const PENDING_POLL: Duration = Duration::from_millis(100);

pub struct TranslationWorker {
    shared: Arc<Shared>,
    thread_id: ThreadId,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct Shared {
    cancelled: std::sync::atomic::AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
    on_update: Arc<TranslationObserver>,
    options: TranslationWorkerOptions,
    report_running: bool,
}

struct State {
    translator: Arc<dyn Translator>,
    target: String,
    generation: i64,
    closing: bool,
    last_pending: bool,
    queue: VecDeque<TranslationUnit>,
    partials: Vec<(TranslationUnit, Instant)>,
    latest: HashMap<String, (TranslationUnit, u64)>,
    revision: u64,
    pending_keys: HashSet<String>,
    cache: VecDeque<CachedTranslation>,
}

struct CachedTranslation {
    pending_start: Option<f64>,
    source_language: String,
    source_text: String,
    text: String,
}

impl TranslationWorker {
    pub fn new(
        translator: Arc<dyn Translator>,
        target_language: &str,
        on_update: Arc<TranslationObserver>,
        options: TranslationWorkerOptions,
    ) -> Result<Self, String> {
        Self::with_progress(translator, target_language, on_update, options, false)
    }

    pub fn with_progress(
        translator: Arc<dyn Translator>,
        target_language: &str,
        on_update: Arc<TranslationObserver>,
        options: TranslationWorkerOptions,
        report_running: bool,
    ) -> Result<Self, String> {
        if !supported(target_language) || options.queue_limit == 0 {
            return Err("翻译语言或队列预算无效".into());
        }
        let shared = Arc::new(Shared {
            cancelled: Default::default(),
            state: Mutex::new(State {
                translator,
                target: target_language.into(),
                generation: 0,
                closing: false,
                last_pending: false,
                queue: VecDeque::new(),
                partials: Vec::new(),
                latest: HashMap::new(),
                revision: 0,
                pending_keys: HashSet::new(),
                cache: VecDeque::new(),
            }),
            changed: Condvar::new(),
            on_update,
            options,
            report_running,
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("subtitle-translation".into())
            .spawn(move || {
                // Injected translators can call native transports.
                let _ = catch_unwind(AssertUnwindSafe(|| worker.run()));
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            shared,
            thread_id: thread.thread().id(),
            thread: Mutex::new(Some(thread)),
        })
    }

    /// None keeps the current translator. Success resets work and returns the new generation.
    pub fn configure(
        &self,
        translator: Option<Arc<dyn Translator>>,
        target_language: &str,
    ) -> Result<i64, String> {
        if !supported(target_language) {
            return Err("不支持的翻译语言".into());
        }
        let mut state = self.shared.state.lock();
        state.generation += 1;
        let previous =
            translator.map(|translator| std::mem::replace(&mut state.translator, translator));
        state.target = target_language.into();
        state.queue.clear();
        state.partials.clear();
        state.latest.clear();
        state.pending_keys.clear();
        state.cache.clear();
        let generation = state.generation;
        self.shared.changed.notify_all();
        drop(state);
        drop(previous);
        Ok(generation)
    }

    /// Retire only revised cues. Queued work is dropped and any in-flight
    /// completion will fail the latest-unit check without affecting other cues.
    pub fn retire(&self, keys: &[String]) {
        let keys: HashSet<&str> = keys.iter().map(String::as_str).collect();
        let mut state = self.shared.state.lock();
        state.queue.retain(|unit| !keys.contains(unit.key.as_str()));
        state
            .partials
            .retain(|(unit, _)| !keys.contains(unit.key.as_str()));
        for key in keys {
            state.latest.remove(key);
            state.pending_keys.remove(key);
        }
    }

    pub fn reset_pending(&self, keys: &[String]) {
        let keys: HashSet<&str> = keys.iter().map(String::as_str).collect();
        let mut state = self.shared.state.lock();
        let State {
            partials,
            latest,
            pending_keys,
            ..
        } = &mut *state;
        partials.retain(|(unit, _)| {
            let keep = keys.contains(unit.key.as_str());
            if !keep {
                latest.remove(&unit.key);
            }
            keep
        });
        pending_keys.retain(|key| {
            let keep = keys.contains(key.as_str());
            if !keep && latest.get(key).is_some_and(|(unit, _)| unit.pending) {
                latest.remove(key);
            }
            keep
        });
    }

    pub fn submit(&self, unit: TranslationUnit) {
        if let Some((_, Some(skipped))) = self.enqueue(unit) {
            self.shared.notify(skipped);
        }
    }

    /// Caller publishes the accepted submission and any eviction in its own
    /// ordered event stream. No observer is called synchronously here.
    pub fn enqueue(
        &self,
        unit: TranslationUnit,
    ) -> Option<(TranslationResult, Option<TranslationResult>)> {
        if strip(&unit.text).is_empty() {
            return None;
        }

        let mut state = self.shared.state.lock();
        if state.closing || state.is_latest(&unit) {
            return None;
        }
        let queued = result(
            unit.clone(),
            state.target.clone(),
            state.generation,
            "queued",
            String::new(),
            String::new(),
        );
        state.revision += 1;
        let revision = state.revision;
        if state
            .latest
            .insert(unit.key.clone(), (unit.clone(), revision))
            .is_some()
        {
            state.queue.retain(|old| old.key != unit.key);
            state.partials.retain(|(old, _)| old.key != unit.key);
        }
        let skipped = if unit.pending {
            state.pending_keys.insert(unit.key.clone());
            let now = (self.shared.options.clock)();
            if let Some(slot) = state
                .partials
                .iter_mut()
                .find(|(previous, _)| previous.key == unit.key)
            {
                *slot = (unit, now);
            } else {
                state.partials.push((unit, now));
            }
            None
        } else {
            state.pending_keys.remove(&unit.key);
            let dropped = if state.queue.len() >= self.shared.options.queue_limit {
                state.queue.pop_front()
            } else {
                None
            };
            state.queue.push_back(unit);
            dropped.map(|dropped| {
                if state.is_latest(&dropped) {
                    state.latest.remove(&dropped.key);
                }
                result(
                    dropped,
                    state.target.clone(),
                    state.generation,
                    "skipped",
                    String::new(),
                    "翻译积压，已优先处理较新的字幕".into(),
                )
            })
        };
        self.shared.changed.notify_one();
        Some((queued, skipped))
    }

    pub fn generation(&self) -> i64 {
        self.shared.state.lock().generation
    }

    pub fn close(&self, wait: bool) {
        {
            let mut state = self.shared.state.lock();
            self.shared
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
            state.closing = true;
            state.queue.clear();
            state.partials.clear();
            state.latest.clear();
            state.pending_keys.clear();
            state.cache.clear();
            self.shared.changed.notify_all();
        }
        if wait && thread::current().id() != self.thread_id {
            // Serialize joins so concurrent callers all wait for the worker to exit.
            let mut thread = self.thread.lock();
            if let Some(handle) = thread.as_ref() {
                let deadline = Instant::now() + Duration::from_millis(250);
                while !handle.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                }
                if handle.is_finished() {
                    let _ = thread.take().unwrap().join();
                }
            }
        }
    }
}

impl Drop for TranslationWorker {
    fn drop(&mut self) {
        self.close(false);
    }
}

impl State {
    fn is_latest(&self, unit: &TranslationUnit) -> bool {
        self.latest
            .get(&unit.key)
            .is_some_and(|(current, _)| current == unit)
    }

    fn take(&mut self, now: Instant, debounce: Duration) -> Option<TranslationUnit> {
        if (!self.last_pending || self.queue.is_empty())
            && let Some(index) = self
                .partials
                .iter()
                .rposition(|(_, submitted)| now.saturating_duration_since(*submitted) >= debounce)
        {
            self.last_pending = true;
            return Some(self.partials.remove(index).0);
        }
        let unit = self.queue.pop_front()?;
        self.last_pending = false;
        Some(unit)
    }
}

impl Shared {
    fn notify(&self, result: TranslationResult) {
        let _ = catch_unwind(AssertUnwindSafe(|| (self.on_update)(result)));
    }

    fn run(&self) {
        loop {
            let (unit, generation, translator, target, cached, revision) = {
                let mut state = self.state.lock();
                if state.closing {
                    return;
                }
                let Some(unit) = state.take((self.options.clock)(), self.options.debounce) else {
                    if state.partials.is_empty() {
                        self.changed.wait(&mut state);
                    } else {
                        self.changed.wait_for(&mut state, PENDING_POLL);
                    }
                    continue;
                };
                if !state.is_latest(&unit) {
                    continue;
                }
                let cached = state
                    .cache
                    .iter()
                    .rev()
                    .find(|entry| {
                        !unit.pending
                            && entry
                                .pending_start
                                .is_none_or(|start| start == unit.start_seconds)
                            && entry.source_language == unit.source_language
                            && entry.source_text == unit.text
                    })
                    .map(|entry| entry.text.clone());
                let revision = state.latest[&unit.key].1;
                (
                    unit,
                    state.generation,
                    Arc::clone(&state.translator),
                    state.target.clone(),
                    cached,
                    revision,
                )
            };
            let cache_hit = cached.is_some();
            if self.report_running && !cache_hit {
                self.notify(result(
                    unit.clone(),
                    target.clone(),
                    generation,
                    "running",
                    String::new(),
                    String::new(),
                ));
            }
            let translated = cached
                .map_or_else(
                    || {
                        catch_unwind(AssertUnwindSafe(|| {
                            translator.translate_cancellable(
                                &unit.text,
                                &unit.source_language,
                                &target,
                                &self.cancelled,
                            )
                        }))
                        .unwrap_or_else(|_| Err("翻译任务执行失败，请重试".into()))
                    },
                    Ok,
                )
                .and_then(|text| {
                    let text = strip(&text);
                    if text.is_empty() {
                        Err("翻译服务返回空内容".into())
                    } else {
                        Ok(text.to_owned())
                    }
                });
            let update = {
                let mut state = self.state.lock();
                if state.closing
                    || generation != state.generation
                    || !state
                        .latest
                        .get(&unit.key)
                        .is_some_and(|(_, r)| *r == revision)
                {
                    continue;
                }
                if !cache_hit && let Ok(text) = &translated {
                    if state.cache.len() == CACHE_LIMIT {
                        state.cache.pop_front();
                    }
                    state.cache.push_back(CachedTranslation {
                        pending_start: unit.pending.then_some(unit.start_seconds),
                        source_language: unit.source_language.clone(),
                        source_text: unit.text.clone(),
                        text: text.clone(),
                    });
                }
                if translated.is_err() {
                    state.latest.remove(&unit.key);
                }
                let (status, text, error) = match translated {
                    Ok(text) => ("ready", text, String::new()),
                    Err(error) => ("error", String::new(), error),
                };
                result(unit, target, generation, status, text, error)
            };
            self.notify(update);
        }
    }
}

fn supported(language: &str) -> bool {
    matches!(language, "zh" | "ja" | "en")
}

fn result(
    unit: TranslationUnit,
    target_language: String,
    generation: i64,
    state: &str,
    text: String,
    error: String,
) -> TranslationResult {
    TranslationResult {
        key: unit.key,
        source_text: unit.text,
        text,
        target_language,
        start_seconds: unit.start_seconds,
        pending: unit.pending,
        state: state.into(),
        error,
        generation,
    }
}
