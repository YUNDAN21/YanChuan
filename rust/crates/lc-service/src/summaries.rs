use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use lc_meetings::MeetingStore;
use lc_meetings::worker::{
    SummaryClient, SummaryObserver, SummaryUpdate, SummaryWorker, SummaryWorkerOptions,
};
use parking_lot::{Condvar, Mutex, MutexGuard};

use crate::{MeetingSettings, Result, ServiceError};

pub type SummaryClientFactory =
    dyn Fn(&MeetingSettings) -> Result<Arc<dyn SummaryClient>> + Send + Sync;

/// Owns the current worker and any workers still draining after a meeting switch.
pub trait SummaryManager: Send + Sync {
    fn has_worker(&self) -> bool;
    fn has_running_worker(&self) -> bool {
        self.has_worker()
    }
    fn is_busy(&self) -> bool;
    fn is_pending(&self) -> bool;

    fn ensure_worker(
        &self,
        store: Arc<MeetingStore>,
        settings: &MeetingSettings,
        automatic: bool,
        on_update: Arc<SummaryObserver>,
    ) -> Result<()>;

    fn request(&self) -> Result<bool> {
        Err(ServiceError::not_implemented())
    }

    fn close_current(&self, drain: bool) -> Result<()>;

    /// Accept the detached store. Close it before returning unless the background pool owns it.
    /// Return `true` if the background pool took ownership to drain pending work.
    fn retire(&self, store: Option<Arc<MeetingStore>>) -> Result<bool> {
        if let Some(store) = store {
            store.close()?;
        }
        Ok(false)
    }

    /// Restore ownership with callbacks gated until the service publishes meeting.loaded.
    fn resume_background(&self, _directory: &Path) -> Result<Option<Arc<MeetingStore>>> {
        Ok(None)
    }

    fn resume_updates(&self, _store: &Arc<MeetingStore>) {}

    /// Refuse pending work; otherwise release the worker and close its store before returning.
    fn release_background(&self, _directory: &Path) -> Result<()> {
        Ok(())
    }

    fn set_client(&self, _client: Arc<dyn SummaryClient>) {}

    fn configure(&self, _interval: Duration, _automatic: bool) {}

    fn shutdown(&self, _timeout: Duration) -> Result<()> {
        Ok(())
    }
}

/// The production manager. Service commands serialize lifecycle changes;
/// worker callbacks never acquire the manager's ownership lock.
pub struct DesktopSummaryManager {
    factory: Arc<SummaryClientFactory>,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    shared: Arc<ManagerShared>,
}

#[derive(Default)]
struct ManagerShared {
    state: Mutex<ManagerState>,
    closed: Condvar,
    #[cfg(test)]
    close_hook: Mutex<Option<Arc<BackgroundCloseHook>>>,
}

#[cfg(test)]
type BackgroundCloseHook = dyn Fn(&MeetingStore) -> lc_meetings::Result<()> + Send + Sync;

#[derive(Default)]
struct ManagerState {
    current: Option<Arc<ManagedWorker>>,
    background: HashMap<PathBuf, Arc<ManagedWorker>>,
    closing: HashSet<PathBuf>,
}

struct ManagedWorker {
    worker: SummaryWorker,
    store: Arc<MeetingStore>,
    updates: Arc<UpdateGate>,
}

struct UpdateGate {
    observer: Arc<SummaryObserver>,
    state: Mutex<DeliveryState>,
}

struct DeliveryState {
    mode: Delivery,
    ready: VecDeque<SummaryUpdate>,
    dispatching: bool,
}

enum Delivery {
    Current,
    Background,
    Resuming(Vec<SummaryUpdate>),
}

impl UpdateGate {
    fn new(observer: Arc<SummaryObserver>) -> Self {
        Self {
            observer,
            state: Mutex::new(DeliveryState {
                mode: Delivery::Current,
                ready: VecDeque::new(),
                dispatching: false,
            }),
        }
    }

    fn update(&self, update: SummaryUpdate) {
        {
            let mut state = self.state.lock();
            match &mut state.mode {
                Delivery::Current => state.ready.push_back(update),
                Delivery::Background => return,
                Delivery::Resuming(updates) => {
                    updates.push(update);
                    return;
                }
            }
        }
        self.dispatch();
    }

    fn resume(&self) {
        {
            let mut state = self.state.lock();
            if let Delivery::Resuming(updates) = &mut state.mode {
                let updates = std::mem::take(updates);
                state.ready.extend(updates);
                state.mode = Delivery::Current;
            }
        }
        self.dispatch();
    }

    fn dispatch(&self) {
        {
            let mut state = self.state.lock();
            if state.dispatching {
                return;
            }
            state.dispatching = true;
        }
        loop {
            let update = {
                let mut state = self.state.lock();
                let Some(update) = state.ready.pop_front() else {
                    state.dispatching = false;
                    return;
                };
                update
            };
            let _ = catch_unwind(AssertUnwindSafe(|| (self.observer)(update)));
        }
    }
}

impl DesktopSummaryManager {
    pub fn new(factory: Arc<SummaryClientFactory>) -> Self {
        Self::with_clock(factory, Arc::new(Instant::now))
    }

    pub fn with_clock(
        factory: Arc<SummaryClientFactory>,
        clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            factory,
            clock,
            shared: Arc::new(ManagerShared::default()),
        }
    }

    fn current(&self) -> Option<Arc<ManagedWorker>> {
        self.shared.state.lock().current.clone()
    }
}

impl ManagerShared {
    fn wait_for_close(&self, key: &Path) -> MutexGuard<'_, ManagerState> {
        let mut state = self.state.lock();
        while state.closing.contains(key) {
            self.closed.wait(&mut state);
        }
        state
    }

    fn finish_background(
        &self,
        key: PathBuf,
        entry: Arc<ManagedWorker>,
        retry_on_error: bool,
    ) -> Result<()> {
        let result = self.close_store(&entry.store);
        let mut state = self.state.lock();
        if result.is_err() && retry_on_error {
            // Python retains an automatic release's entry if close fails.
            state.background.insert(key.clone(), entry);
        }
        state.closing.remove(&key);
        self.closed.notify_all();
        result.map_err(ServiceError::from)
    }

    fn close_store(&self, store: &MeetingStore) -> lc_meetings::Result<()> {
        #[cfg(test)]
        {
            let hook = self.close_hook.lock().clone();
            if let Some(hook) = hook {
                return hook(store);
            }
        }
        store.close()
    }
}

fn directory_key(directory: &Path) -> PathBuf {
    directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_owned())
}

impl SummaryManager for DesktopSummaryManager {
    fn has_worker(&self) -> bool {
        self.current().is_some()
    }

    fn has_running_worker(&self) -> bool {
        self.current().is_some_and(|entry| entry.worker.running())
    }

    fn is_busy(&self) -> bool {
        self.current().is_some_and(|entry| entry.worker.is_busy())
    }

    fn is_pending(&self) -> bool {
        self.current()
            .is_some_and(|entry| entry.worker.is_pending())
    }

    fn ensure_worker(
        &self,
        store: Arc<MeetingStore>,
        settings: &MeetingSettings,
        automatic: bool,
        on_update: Arc<SummaryObserver>,
    ) -> Result<()> {
        if !automatic && self.has_running_worker() {
            return Ok(());
        }
        let minutes = settings
            .interval_minutes
            .filter(|minutes| (1..=120).contains(minutes))
            .ok_or_else(|| ServiceError::request_failed("自动总结间隔须为 1–120 分钟"))?;
        if automatic
            && let Some(entry) = self.current()
            && entry
                .worker
                .resume_automatic(Duration::from_secs(minutes as u64 * 60))?
        {
            return Ok(());
        }
        let client = (self.factory)(settings)?;
        let updates = Arc::new(UpdateGate::new(on_update));
        let gate = updates.clone();
        let worker = SummaryWorker::new(
            store.clone(),
            client,
            SummaryWorkerOptions {
                interval: Duration::from_secs(minutes as u64 * 60),
                automatic,
                clock: self.clock.clone(),
                ..SummaryWorkerOptions::default()
            },
            Arc::new(move |update| gate.update(update)),
        )?;
        let entry = Arc::new(ManagedWorker {
            worker,
            store,
            updates,
        });
        let previous = self.shared.state.lock().current.replace(entry.clone());
        if let Some(previous) = previous {
            previous.worker.wait(None);
        }
        if let Err(error) = entry.worker.start() {
            self.shared.state.lock().current = None;
            return Err(error.into());
        }
        Ok(())
    }

    fn request(&self) -> Result<bool> {
        self.current()
            .map_or(Ok(false), |entry| Ok(entry.worker.request()?))
    }

    fn close_current(&self, drain: bool) -> Result<()> {
        if let Some(entry) = self.current() {
            entry.worker.close(drain);
        }
        Ok(())
    }

    fn retire(&self, store: Option<Arc<MeetingStore>>) -> Result<bool> {
        let entry = self.shared.state.lock().current.take();
        if let Some(entry) = entry {
            entry.updates.state.lock().mode = Delivery::Background;
            entry.worker.close(false);
            if entry.worker.is_pending() {
                let key = directory_key(entry.store.directory());
                self.shared
                    .state
                    .lock()
                    .background
                    .insert(key.clone(), entry.clone());
                let shared = self.shared.clone();
                thread::Builder::new()
                    .name("meeting-summary-release".into())
                    .spawn(move || {
                        entry.worker.wait(None);
                        {
                            let mut state = shared.state.lock();
                            if !state
                                .background
                                .get(&key)
                                .is_some_and(|current| Arc::ptr_eq(current, &entry))
                            {
                                return;
                            }
                            state.background.remove(&key);
                            state.closing.insert(key.clone());
                        }
                        if shared.finish_background(key, entry, true).is_err() {
                            crate::events::diagnostic(
                                "WARN",
                                "summary",
                                format_args!("后台会议库关闭失败"),
                            );
                        }
                    })
                    .map_err(|_| ServiceError::request_failed("can't start new thread"))?;
                return Ok(true);
            }
            entry.worker.wait(None);
            entry.store.close()?;
            if store
                .as_ref()
                .is_some_and(|store| !Arc::ptr_eq(store, &entry.store))
            {
                store.unwrap().close()?;
            }
        } else if let Some(store) = store {
            store.close()?;
        }
        Ok(false)
    }

    fn resume_background(&self, directory: &Path) -> Result<Option<Arc<MeetingStore>>> {
        let key = directory_key(directory);
        let mut state = self.shared.wait_for_close(&key);
        let Some(entry) = state.background.remove(&key) else {
            return Ok(None);
        };
        entry.updates.state.lock().mode = Delivery::Resuming(Vec::new());
        let store = entry.store.clone();
        state.current = Some(entry);
        Ok(Some(store))
    }

    fn resume_updates(&self, store: &Arc<MeetingStore>) {
        if let Some(entry) = self
            .current()
            .filter(|entry| Arc::ptr_eq(&entry.store, store))
        {
            entry.updates.resume();
        }
    }

    fn release_background(&self, directory: &Path) -> Result<()> {
        let key = directory_key(directory);
        let entry = {
            let mut state = self.shared.wait_for_close(&key);
            let Some(entry) = state.background.get(&key) else {
                return Ok(());
            };
            if entry.worker.is_pending() {
                return Err(ServiceError::request_failed(
                    "该会议正在总结，请等总结完成后再删除",
                ));
            }
            let entry = state.background.remove(&key).unwrap();
            // A concurrent reopen/delete must still wait for this store's handle.
            state.closing.insert(key.clone());
            entry
        };
        entry.worker.wait(None);
        self.shared.finish_background(key, entry, false)
    }

    fn set_client(&self, client: Arc<dyn SummaryClient>) {
        if let Some(entry) = self.current() {
            entry.worker.set_client(client);
        }
    }

    fn configure(&self, interval: Duration, automatic: bool) {
        if let Some(entry) = self.current() {
            let _ = entry.worker.configure(interval, automatic);
        }
    }

    fn shutdown(&self, timeout: Duration) -> Result<()> {
        let started = Instant::now();
        let entries = {
            let mut state = self.shared.state.lock();
            while !state.closing.is_empty() {
                self.shared.closed.wait(&mut state);
            }
            let current = state.current.take();
            state
                .background
                .drain()
                .map(|(_, entry)| entry)
                .chain(current)
                .collect::<Vec<_>>()
        };
        for entry in &entries {
            entry.updates.state.lock().mode = Delivery::Background;
            entry.worker.close(false);
        }
        for entry in &entries {
            if !entry
                .worker
                .wait(Some(timeout.saturating_sub(started.elapsed())))
            {
                entry.worker.abandon();
            }
        }
        let mut result = Ok(());
        for entry in entries {
            if let Err(error) = entry.store.close() {
                result = Err(error.into());
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::test_support::Scratch;
    use lc_meetings::{MeetingError, TranscriptEntry};
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(4);

    struct GatedClient {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl SummaryClient for GatedClient {
        fn model(&self) -> &str {
            "fixture"
        }

        fn summarize(
            &self,
            _: &str,
            _: &[TranscriptEntry],
            _: &str,
        ) -> lc_meetings::Result<String> {
            self.entered.send(()).unwrap();
            self.release.lock().recv_timeout(WAIT).unwrap();
            Ok("已完成".into())
        }
    }

    fn started_worker(
        root: &Scratch,
        observer: Arc<SummaryObserver>,
    ) -> (
        Arc<DesktopSummaryManager>,
        Arc<MeetingStore>,
        mpsc::Sender<()>,
    ) {
        let (entered, started) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let client = Arc::new(GatedClient {
            entered,
            release: Mutex::new(blocked),
        });
        let manager = Arc::new(DesktopSummaryManager::new(Arc::new(move |_| {
            Ok(client.clone())
        })));
        let store = Arc::new(MeetingStore::create(root.path(), "释放会议库").unwrap());
        store.append("one", 0.0, 1.0, "确认第一条。").unwrap();
        manager
            .ensure_worker(store.clone(), &MeetingSettings::default(), false, observer)
            .unwrap();
        assert!(manager.request().unwrap());
        started.recv_timeout(WAIT).unwrap();
        (manager, store, release)
    }

    #[test]
    fn test_finished_background_summary_closes_its_store_before_leaving() {
        let root = Scratch::new();
        let (manager, store, release) = started_worker(&root, Arc::new(|_| {}));
        let (closing, entered) = mpsc::channel();
        let (close, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        *manager.shared.close_hook.lock() = Some(Arc::new(move |store| {
            closing.send(()).unwrap();
            blocked.lock().recv_timeout(WAIT).unwrap();
            store.close()
        }));
        assert!(manager.retire(Some(store.clone())).unwrap());
        release.send(()).unwrap();
        entered.recv_timeout(WAIT).unwrap();

        let key = directory_key(store.directory());
        let state = manager
            .shared
            .state
            .try_lock()
            .expect("manager lock held during SQLite close");
        assert!(state.closing.contains(&key));
        drop(state);
        assert!(store.metadata().is_ok());
        let (send, finished) = mpsc::channel();
        let releaser = {
            let (manager, store) = (manager.clone(), store.clone());
            thread::spawn(move || {
                manager.release_background(store.directory()).unwrap();
                send.send(store.metadata()).unwrap();
            })
        };
        assert_eq!(
            finished.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );

        close.send(()).unwrap();
        assert!(finished.recv_timeout(WAIT).unwrap().is_err());
        releaser.join().unwrap();
        let state = manager.shared.state.lock();
        assert!(!state.closing.contains(&key));
        assert!(!state.background.contains_key(&key));
    }

    #[test]
    fn explicit_release_waits_for_worker_without_holding_manager_lock() {
        let root = Scratch::new();
        let (finishing, observer_entered) = mpsc::channel();
        let (allow_return, observer_gate) = mpsc::channel();
        let observer_gate = Mutex::new(observer_gate);
        let observer = Arc::new(move |event| {
            if event == SummaryUpdate::Busy(false) {
                finishing.send(()).unwrap();
                observer_gate.lock().recv_timeout(WAIT).unwrap();
            }
        });
        let (manager, store, release) = started_worker(&root, observer);
        release.send(()).unwrap();
        observer_entered.recv_timeout(WAIT).unwrap();
        assert!(!manager.is_pending());

        let key = directory_key(store.directory());
        // Model an already adopted background entry whose final observer call
        // is still running. The explicit releaser must wait for that call.
        {
            let mut state = manager.shared.state.lock();
            let entry = state.current.take().unwrap();
            entry.worker.close(false);
            state.background.insert(key.clone(), entry);
        }
        let releaser = {
            let (manager, key) = (manager.clone(), key.clone());
            thread::spawn(move || manager.release_background(&key))
        };
        let started = Instant::now();
        loop {
            if let Some(state) = manager.shared.state.try_lock()
                && state.closing.contains(&key)
            {
                assert!(!state.background.contains_key(&key));
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "wait held the manager lock"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(store.metadata().is_ok());
        allow_return.send(()).unwrap();
        releaser.join().unwrap().unwrap();
        assert!(store.metadata().is_err());
    }

    #[test]
    fn automatic_close_failure_is_retryable_and_explicit_failure_releases_entry() {
        let root = Scratch::new();
        let (manager, store, release) = started_worker(&root, Arc::new(|_| {}));
        let (attempted, attempts) = mpsc::channel();
        *manager.shared.close_hook.lock() = Some(Arc::new(move |_| {
            attempted.send(()).unwrap();
            Err(MeetingError::request_failed("测试关库失败"))
        }));
        assert!(manager.retire(Some(store.clone())).unwrap());
        release.send(()).unwrap();
        attempts.recv_timeout(WAIT).unwrap();

        // The automatic failure leaves an entry available to the explicit release.
        let error = manager.release_background(store.directory()).unwrap_err();
        assert_eq!(error, ServiceError::request_failed("测试关库失败"));
        attempts.recv_timeout(WAIT).unwrap();
        // Python removes the entry before an explicit close, even if close fails.
        manager.release_background(store.directory()).unwrap();
        assert!(attempts.try_recv().is_err());
        assert!(
            manager
                .resume_background(store.directory())
                .unwrap()
                .is_none()
        );
        assert!(store.metadata().is_ok());
        store.close().unwrap();
    }

    #[test]
    fn resumed_updates_precede_concurrent_live_updates() {
        let (send, events) = mpsc::channel();
        let (allow_return, first_observer) = mpsc::channel();
        let first_observer = Mutex::new(first_observer);
        let gate = Arc::new(UpdateGate::new(Arc::new(move |event| {
            let first = event == SummaryUpdate::Busy(true);
            send.send(event).unwrap();
            if first {
                first_observer.lock().recv_timeout(WAIT).unwrap();
            }
        })));
        gate.state.lock().mode = Delivery::Resuming(Vec::new());
        gate.update(SummaryUpdate::Busy(true));
        gate.update(SummaryUpdate::Export(String::new()));
        let resumer = {
            let gate = gate.clone();
            thread::spawn(move || gate.resume())
        };
        assert_eq!(
            events.recv_timeout(WAIT).unwrap(),
            SummaryUpdate::Busy(true)
        );
        let (sent, submitted) = mpsc::channel();
        let producer = {
            let gate = gate.clone();
            thread::spawn(move || {
                gate.update(SummaryUpdate::Busy(false));
                sent.send(()).unwrap();
            })
        };
        submitted.recv_timeout(WAIT).unwrap();
        assert!(events.try_recv().is_err());
        allow_return.send(()).unwrap();
        assert_eq!(
            events.recv_timeout(WAIT).unwrap(),
            SummaryUpdate::Export(String::new())
        );
        assert_eq!(
            events.recv_timeout(WAIT).unwrap(),
            SummaryUpdate::Busy(false)
        );
        assert!(events.try_recv().is_err());
        producer.join().unwrap();
        resumer.join().unwrap();
    }
}
