//! Persistent native connection pool with per-turn callback isolation and idle reclamation.
use super::{
    Agent, ClientError, Engine, Error, Job, Launch, Reply, Shared, Stop, Submission, codex,
    connection::{PoolLease, RawConnection, WarmConnection},
    input,
    interaction::{Callbacks, TurnRouter},
    metrics, stdio,
};
use crate::{Harness, Key, TraceContext, ports::ExecutionStore};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

/// Configuration for [`SessionPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolConfig {
    /// How long an idle warm connection stays alive before automatic disconnection.
    pub idle_timeout: Duration,
    /// Maximum number of idle warm connections retained simultaneously.
    pub max_idle: usize,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(300),
            max_idle: 8,
        }
    }
}

/// Snapshot of pool occupancy and reuse counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Connections currently executing a turn.
    pub active: usize,
    /// Warm connections parked idle and ready for immediate reuse.
    pub idle: usize,
    /// Turns that reused an already attached warm connection.
    pub hits: u64,
    /// Turns that had to open a fresh or restored connection.
    pub misses: u64,
    /// Warm connections reclaimed due to idle timeout, LRU capacity, or explicit eviction.
    pub evictions: u64,
}

type SlotKey = (Key, String);

struct ExitLatch {
    done: Mutex<bool>,
    cv: Condvar,
}

impl ExitLatch {
    fn new() -> Self {
        Self {
            done: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn signal(&self) {
        *self.done.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn wait_timeout(&self, deadline: Instant) -> bool {
        let mut done = self.done.lock().unwrap();
        while !*done {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, timeout) = self.cv.wait_timeout(done, remaining).unwrap();
            done = guard;
            if timeout.timed_out() && !*done {
                return false;
            }
        }
        true
    }
}

struct SlotEntry {
    id: u64,
    cwd: PathBuf,
    tx: mpsc::UnboundedSender<WorkerCmd>,
    keep_alive: Arc<AtomicBool>,
    busy: bool,
    warm_ready: bool,
    idle_since: Option<Instant>,
    exited: Arc<ExitLatch>,
}

struct PoolState {
    slots: HashMap<SlotKey, SlotEntry>,
    next_id: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    shutdown: bool,
}

impl PoolState {
    fn new() -> Self {
        Self {
            slots: HashMap::new(),
            next_id: 1,
            hits: 0,
            misses: 0,
            evictions: 0,
            shutdown: false,
        }
    }
}

pub(super) struct PoolInner {
    config: PoolConfig,
    state: Mutex<PoolState>,
}

impl Drop for PoolInner {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.shutdown = true;
        let drained: Vec<_> = state.slots.drain().map(|(_, e)| e).collect();
        drop(state);
        for entry in drained {
            entry.keep_alive.store(false, Ordering::Release);
            let _ = entry.tx.send(WorkerCmd::Disconnect);
        }
    }
}

/// Reusable persistent connection pool for [`Agent::start_pooled`].
///
/// Connections stay pinned to their owning worker thread and Tokio runtime, are only reused when
/// logical key, runtime profile, bound native session ID, and full runtime configuration all match,
/// and are reclaimed automatically after [`PoolConfig::idle_timeout`] or on LRU eviction.
#[derive(Clone)]
pub struct SessionPool {
    inner: Arc<PoolInner>,
}

impl Default for SessionPool {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionPool {
    pub fn new() -> Self {
        Self::with_config(PoolConfig::default())
    }

    pub fn with_config(config: PoolConfig) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                config,
                state: Mutex::new(PoolState::new()),
            }),
        }
    }

    pub fn config(&self) -> PoolConfig {
        self.inner.config
    }

    pub fn stats(&self) -> PoolStats {
        let state = self.inner.state.lock().unwrap();
        let active = state.slots.values().filter(|e| e.busy).count();
        let idle = state
            .slots
            .values()
            .filter(|e| !e.busy && e.warm_ready)
            .count();
        PoolStats {
            active,
            idle,
            hits: state.hits,
            misses: state.misses,
            evictions: state.evictions,
        }
    }

    /// True if an idle warm connection currently exists for this logical conversation key.
    pub fn has_warm(&self, key: &Key) -> bool {
        let state = self.inner.state.lock().unwrap();
        state
            .slots
            .iter()
            .any(|((k, _), entry)| k == key && !entry.busy && entry.warm_ready)
    }

    /// Disconnect any idle warm connections bound to `key`. Active turns finish normally and exit
    /// without re-parking.
    pub fn evict_key(&self, key: &Key) {
        self.evict_matching(|(k, _), _| k == key);
    }

    /// Disconnect any idle warm connections under `cwd`. Active turns finish normally and exit
    /// without re-parking.
    pub fn evict_workspace(&self, cwd: &Path) {
        self.evict_matching(|_, entry| entry.cwd == cwd);
    }

    fn evict_matching(&self, mut pred: impl FnMut(&SlotKey, &SlotEntry) -> bool) {
        let mut to_stop = Vec::new();
        {
            let mut state = self.inner.state.lock().unwrap();
            let keys: Vec<SlotKey> = state
                .slots
                .iter()
                .filter(|(k, e)| pred(k, e))
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                if let Some(entry) = state.slots.get(&key) {
                    entry.keep_alive.store(false, Ordering::Release);
                    if !entry.busy
                        && let Some(removed) = state.slots.remove(&key)
                    {
                        state.evictions += 1;
                        to_stop.push(removed);
                    }
                }
            }
        }
        for entry in to_stop {
            let _ = entry.tx.send(WorkerCmd::Disconnect);
        }
    }

    /// Stop parking new connections and request immediate disconnection of all idle connections.
    pub fn shutdown(&self) {
        let entries = self.mark_shutdown();
        for entry in entries {
            let _ = entry.tx.send(WorkerCmd::Disconnect);
        }
    }

    /// Like [`Self::shutdown`], additionally waiting up to `timeout` for idle workers to finish
    /// disconnecting their child processes.
    pub fn shutdown_and_wait(&self, timeout: Duration) {
        let entries = self.mark_shutdown();
        let deadline = Instant::now() + timeout;
        for entry in &entries {
            let _ = entry.tx.send(WorkerCmd::Disconnect);
        }
        for entry in entries {
            let _ = entry.exited.wait_timeout(deadline);
        }
    }

    fn mark_shutdown(&self) -> Vec<SlotEntry> {
        let mut state = self.inner.state.lock().unwrap();
        state.shutdown = true;
        let mut idle = Vec::new();
        let keys: Vec<SlotKey> = state.slots.keys().cloned().collect();
        for key in keys {
            if let Some(entry) = state.slots.get(&key) {
                entry.keep_alive.store(false, Ordering::Release);
                if !entry.busy
                    && let Some(removed) = state.slots.remove(&key)
                {
                    state.evictions += 1;
                    idle.push(removed);
                }
            }
        }
        idle
    }
}

// Publish the result after the slot is idle, so an immediate send can
// adopt the prepared connection instead of racing into one-shot fallback.
type Publish = Box<dyn FnOnce()>;
type TurnWork = Box<
    dyn FnOnce(&Rc<tokio::runtime::Runtime>, &Rc<RefCell<Option<WarmConnection>>>) -> Publish
        + Send,
>;

enum WorkerCmd {
    Run(TurnWork),
    Disconnect,
}

enum IdleEvent {
    Cmd(WorkerCmd),
    Closed,
    Timeout,
}

impl PoolInner {
    fn record_hit(&self) {
        self.state.lock().unwrap().hits += 1;
    }

    fn record_miss(&self) {
        self.state.lock().unwrap().misses += 1;
    }

    fn finish_turn(&self, slot_key: &SlotKey, slot_id: u64, has_warm: bool) -> bool {
        let mut evicted = Vec::new();
        let keep_waiting = {
            let mut state = self.state.lock().unwrap();
            let shutdown = state.shutdown;
            let Some(entry) = state.slots.get_mut(slot_key) else {
                return false;
            };
            if entry.id != slot_id {
                return false;
            }
            if !has_warm || shutdown || !entry.keep_alive.load(Ordering::Acquire) {
                state.slots.remove(slot_key);
                return false;
            }
            entry.busy = false;
            entry.warm_ready = true;
            entry.idle_since = Some(Instant::now());

            // Enforce max_idle via LRU eviction of other idle slots.
            let max_idle = self.config.max_idle;
            loop {
                let idle_count = state
                    .slots
                    .values()
                    .filter(|e| !e.busy && e.warm_ready)
                    .count();
                if idle_count <= max_idle {
                    break;
                }
                let victim = state
                    .slots
                    .iter()
                    .filter(|(_, e)| !e.busy && e.warm_ready && e.id != slot_id)
                    .min_by_key(|(_, e)| e.idle_since)
                    .map(|(k, _)| k.clone());
                let Some(victim_key) = victim else {
                    break;
                };
                if let Some(removed) = state.slots.remove(&victim_key) {
                    removed.keep_alive.store(false, Ordering::Release);
                    state.evictions += 1;
                    evicted.push(removed);
                }
            }
            true
        };
        for entry in evicted {
            let _ = entry.tx.send(WorkerCmd::Disconnect);
        }
        keep_waiting
    }

    fn try_expire_idle(&self, slot_key: &SlotKey, slot_id: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(entry) = state.slots.get(slot_key) else {
            return true;
        };
        if entry.id != slot_id {
            return true;
        }
        if entry.busy {
            // A new turn was dispatched concurrently; loop back to receive it.
            return false;
        }
        if let Some(removed) = state.slots.remove(slot_key) {
            removed.keep_alive.store(false, Ordering::Release);
            state.evictions += 1;
        }
        true
    }

    fn remove_on_exit(&self, slot_key: &SlotKey, slot_id: u64) {
        let mut state = self.state.lock().unwrap();
        if state.slots.get(slot_key).is_some_and(|e| e.id == slot_id) {
            state.slots.remove(slot_key);
        }
    }
}

pub(super) struct PoolContext {
    pub inner: Weak<PoolInner>,
    pub warm: Rc<RefCell<Option<WarmConnection>>>,
    pub fingerprint: [u8; 32],
    pub keep_alive: Arc<AtomicBool>,
}

impl PoolContext {
    pub(super) fn note_hit(&self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.record_hit();
        }
    }

    pub(super) fn note_miss(&self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.record_miss();
        }
    }

    pub(super) fn lease(
        &self,
        router: Arc<TurnRouter>,
        guard: super::interaction::RouterGuard,
        reused: bool,
    ) -> PoolLease {
        PoolLease {
            warm: self.warm.clone(),
            fingerprint: self.fingerprint,
            router,
            _guard: guard,
            keep_alive: self.keep_alive.clone(),
            reused,
        }
    }
}

pub(super) fn fingerprint(
    launch: &Launch,
    profile: &str,
    cwd: &Path,
    callbacks: &Callbacks,
) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    let feed_bytes = |h: &mut Sha256, tag: u8, bytes: &[u8]| {
        h.update([tag]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    let feed_opt_str = |h: &mut Sha256, val: Option<&str>| match val {
        Some(s) => feed_bytes(h, 1, s.as_bytes()),
        None => h.update([0]),
    };
    let feed_limits = |h: &mut Sha256, limits: &stdio::Limits| {
        h.update(limits.setup.as_nanos().to_le_bytes());
        h.update(limits.turn.as_nanos().to_le_bytes());
        match limits.idle {
            Some(d) => {
                h.update([1]);
                h.update(d.as_nanos().to_le_bytes());
            }
            None => h.update([0]),
        }
        h.update(limits.cancel_grace.as_nanos().to_le_bytes());
        h.update((limits.text_bytes as u64).to_le_bytes());
    };

    let environment = match launch {
        Launch::Codex(config) => &config.environment,
        Launch::Acp(setup) => setup.config.environment(),
    };
    for (key, value) in environment {
        feed_bytes(&mut hash, 0x03, key.as_bytes());
        feed_bytes(&mut hash, 0x04, value.as_bytes());
    }
    feed_bytes(&mut hash, 0x01, profile.as_bytes());
    feed_bytes(&mut hash, 0x02, cwd.as_os_str().as_encoded_bytes());
    hash.update([
        u8::from(callbacks.interactions.is_some()),
        u8::from(callbacks.capture.is_some()),
    ]);

    match launch {
        Launch::Codex(config) => {
            if config.has_custom_callbacks() {
                return None;
            }
            feed_bytes(&mut hash, 0x10, b"codex");
            feed_bytes(
                &mut hash,
                0x11,
                config.program.as_os_str().as_encoded_bytes(),
            );
            feed_opt_str(&mut hash, config.model.as_deref());
            feed_opt_str(&mut hash, config.effort.as_deref());
            let collab = match config.collaboration_mode {
                None => 0u8,
                Some(codex::CollaborationMode::Default) => 1,
                Some(codex::CollaborationMode::Plan) => 2,
            };
            let sandbox = match config.sandbox {
                codex::Sandbox::ReadOnly => 0u8,
                codex::Sandbox::WorkspaceWrite => 1,
            };
            let approval = match config.approval {
                codex::ApprovalPolicy::OnRequest => 0u8,
                codex::ApprovalPolicy::Never => 1,
            };
            hash.update([
                collab,
                u8::from(config.experimental_queue),
                sandbox,
                approval,
                u8::from(callbacks.review_codex),
            ]);
            let mcp_json = serde_json::to_vec(&config.mcp_servers).ok()?;
            feed_bytes(&mut hash, 0x12, &mcp_json);
            let trusted = config.trusted_tools();
            hash.update((trusted.len() as u64).to_le_bytes());
            for (server, tool) in trusted {
                feed_bytes(&mut hash, 0x13, server.as_bytes());
                feed_bytes(&mut hash, 0x14, tool.as_bytes());
            }
            feed_limits(&mut hash, &config.limits);
        }
        Launch::Acp(setup) => {
            if setup.options.permissions.has_custom_callbacks() || setup.options.forms.is_some() {
                return None;
            }
            feed_bytes(&mut hash, 0x20, b"acp");
            let dialect = match setup.dialect {
                crate::runtime::Dialect::Standard => 0u8,
                crate::runtime::Dialect::OpenCode => 1,
                crate::runtime::Dialect::Cursor => 2,
                crate::runtime::Dialect::Copilot => 3,
                crate::runtime::Dialect::Antigravity => 4,
                crate::runtime::Dialect::DeepSeek => 5,
            };
            let perm_mode = match setup.options.permissions.mode() {
                stdio::PermissionMode::Manual => 0u8,
                stdio::PermissionMode::Session => 1,
                stdio::PermissionMode::Auto => 2,
            };
            hash.update([dialect, perm_mode]);
            feed_bytes(
                &mut hash,
                0x21,
                setup.config.command().as_os_str().as_encoded_bytes(),
            );
            let args = setup.config.arguments();
            hash.update((args.len() as u64).to_le_bytes());
            for arg in args {
                feed_bytes(&mut hash, 0x22, arg.as_bytes());
            }
            let mcp_json = serde_json::to_vec(&setup.options.mcp_servers).ok()?;
            feed_bytes(&mut hash, 0x23, &mcp_json);
            let trusted = setup.options.permissions.trusted_tools();
            hash.update((trusted.len() as u64).to_le_bytes());
            for (server, tool) in trusted {
                feed_bytes(&mut hash, 0x24, server.as_bytes());
                feed_bytes(&mut hash, 0x25, tool.as_bytes());
            }
            feed_limits(&mut hash, &setup.options.limits);
        }
    }
    Some(hash.finalize().into())
}

enum DispatchTarget {
    Reuse {
        tx: mpsc::UnboundedSender<WorkerCmd>,
        keep_alive: Arc<AtomicBool>,
    },
    Spawn {
        slot_id: u64,
        rx: mpsc::UnboundedReceiver<WorkerCmd>,
        keep_alive: Arc<AtomicBool>,
        exited: Arc<ExitLatch>,
    },
    FallbackOneShot,
}

fn reserve(pool: &SessionPool, slot_key: &SlotKey, cwd: &Path) -> DispatchTarget {
    let mut state = pool.inner.state.lock().unwrap();
    if state.shutdown {
        DispatchTarget::FallbackOneShot
    } else if let Some(entry) = state.slots.get_mut(slot_key) {
        if entry.busy || entry.tx.is_closed() {
            DispatchTarget::FallbackOneShot
        } else {
            entry.busy = true;
            entry.idle_since = None;
            DispatchTarget::Reuse {
                tx: entry.tx.clone(),
                keep_alive: entry.keep_alive.clone(),
            }
        }
    } else {
        let slot_id = state.next_id;
        state.next_id += 1;
        let (tx, rx) = mpsc::unbounded_channel();
        let keep_alive = Arc::new(AtomicBool::new(true));
        let exited = Arc::new(ExitLatch::new());
        state.slots.insert(
            slot_key.clone(),
            SlotEntry {
                id: slot_id,
                cwd: cwd.to_owned(),
                tx,
                keep_alive: keep_alive.clone(),
                busy: true,
                warm_ready: false,
                idle_since: None,
                exited: exited.clone(),
            },
        );
        DispatchTarget::Spawn {
            slot_id,
            rx,
            keep_alive,
            exited,
        }
    }
}

fn dispatch(
    pool: &SessionPool,
    slot_key: SlotKey,
    target: DispatchTarget,
    make_work: impl FnOnce(Arc<AtomicBool>) -> TurnWork,
) -> Result<(), Error> {
    match target {
        DispatchTarget::Reuse { tx, keep_alive } => {
            if tx.send(WorkerCmd::Run(make_work(keep_alive))).is_err() {
                // Worker exited between check and send; report clean worker stop rather than
                // losing the already-constructed channels (rare race only on concurrent drop).
                return Err(Error::WorkerStopped);
            }
        }
        DispatchTarget::Spawn {
            slot_id,
            rx,
            keep_alive,
            exited,
        } => {
            let first = make_work(keep_alive);
            let pool_weak = Arc::downgrade(&pool.inner);
            let idle_timeout = pool.inner.config.idle_timeout;
            let worker_key = slot_key.clone();
            let spawn = thread::Builder::new()
                .name("turnforge-pool".into())
                .spawn(move || {
                    run_pool_worker(
                        pool_weak,
                        worker_key,
                        slot_id,
                        idle_timeout,
                        rx,
                        first,
                        exited,
                    );
                });
            if let Err(io_err) = spawn {
                pool.inner.remove_on_exit(&slot_key, slot_id);
                return Err(io_err.into());
            }
        }
        DispatchTarget::FallbackOneShot => return Err(Error::WorkerStopped),
    }

    Ok(())
}

impl Agent {
    /// Explicitly open or update an unbound ACP draft. Never prompts, restores,
    /// writes a receipt, consumes queued work, or replaces a bound connection.
    pub async fn prepare_acp(
        self,
        pool: &SessionPool,
        key: Key,
    ) -> Result<super::AcpControls, Error> {
        self.load_acp_controls(pool, key, None).await
    }

    /// Read the controls of an idle, bound conversation. Never creates a
    /// session, replays a prompt, changes options or claims a receipt.
    #[cfg(feature = "sqlite")]
    pub async fn restore_acp_controls(
        self,
        pool: &SessionPool,
        key: Key,
        db: &Path,
    ) -> Result<super::AcpControls, Error> {
        let Launch::Acp(setup) = &self.launch else {
            return Err(ClientError::MethodNotFound.into());
        };
        if !setup.settings.is_empty() {
            return Err(ClientError::Configuration.into());
        }
        let thread = Harness::open(db)?.idle_thread(&key, self.profile())?;
        self.load_acp_controls(pool, key, Some(thread)).await
    }

    async fn load_acp_controls(
        self,
        pool: &SessionPool,
        key: Key,
        thread: Option<String>,
    ) -> Result<super::AcpControls, Error> {
        let cwd = PathBuf::from(key.parts()[0]);
        if !cwd.is_absolute() {
            return Err(ClientError::RelativeDirectory.into());
        }
        let fp = fingerprint(&self.launch, &self.profile, &cwd, &self.callbacks)
            .filter(|_| pool.inner.config.max_idle > 0)
            .ok_or(ClientError::Configuration)?;
        let Launch::Acp(setup) = self.launch else {
            return Err(ClientError::MethodNotFound.into());
        };
        let slot_key = (key, self.profile);
        let target = reserve(pool, &slot_key, &cwd);
        let (tx, rx) = oneshot::channel();
        dispatch(pool, slot_key, target, |_| {
            Box::new(move |io, warm| {
                let existing = warm.borrow_mut().take();
                let result = io.block_on(super::connection::prepare_acp(
                    *setup,
                    self.callbacks,
                    &cwd,
                    thread.as_deref(),
                    fp,
                    existing,
                    warm,
                ));
                Box::new(move || {
                    let _ = tx.send(result);
                })
            })
        })?;
        rx.await.map_err(|_| Error::WorkerStopped)?
    }
}

pub(super) fn start_pooled<S: ExecutionStore>(
    agent: Agent,
    pool: &SessionPool,
    store: impl FnOnce() -> crate::Result<Harness<S>> + Send + 'static,
    key: Key,
    request: String,
    submission: Submission,
    emit: impl Fn(&str) + Send + 'static,
) -> Result<Job, Error> {
    let cwd = PathBuf::from(key.parts()[0]);
    if !cwd.is_absolute() {
        return Err(ClientError::RelativeDirectory.into());
    }
    let Some(fp) = fingerprint(&agent.launch, &agent.profile, &cwd, &agent.callbacks) else {
        return agent.start(store, key, request, submission, emit);
    };
    if pool.inner.config.max_idle == 0 {
        return agent.start(store, key, request, submission, emit);
    }

    let slot_key: SlotKey = (key.clone(), agent.profile.clone());

    let target = reserve(pool, &slot_key, &cwd);
    if matches!(target, DispatchTarget::FallbackOneShot) {
        return agent.start(store, key, request, submission, emit);
    }

    let (tx_reply, rx_reply) = oneshot::channel();
    let (cancel, stop) = watch::channel(false);
    let (steering, receiver) = match agent.launch {
        Launch::Codex(_) if matches!(submission, Submission::Text(_) | Submission::QueueHead) => {
            let (s, r) = codex::steering();
            (Some(s), Some(r))
        }
        _ => (None, None),
    };
    #[cfg(feature = "chord")]
    let observer = agent.progress.observer();
    let meter = metrics::Meter::new();
    #[cfg(feature = "chord")]
    let metrics = meter.observer();
    let cancel_handle = super::CancelHandle {
        signal: cancel,
        #[cfg(feature = "chord")]
        progress: agent.progress.clone(),
    };
    let trace = TraceContext::capture();
    let weak_pool = Arc::downgrade(&pool.inner);

    let make_work = |keep_alive: Arc<AtomicBool>| -> TurnWork {
        Box::new(move |io, warm| {
            #[cfg(feature = "chord")]
            let worker = super::progress::Worker(agent.progress.clone());
            let result = trace.in_scope(|| {
                let (input, media) = input::prepare(submission)?;
                let mut h = store()?;
                let engine = Engine {
                    profile: agent.profile,
                    claim: if input.is_none() { agent.claim } else { None },
                    cwd,
                    request,
                    launch: RefCell::new(Some((agent.launch, agent.callbacks, receiver))),
                    pool: Some(PoolContext {
                        inner: weak_pool,
                        warm: warm.clone(),
                        fingerprint: fp,
                        keep_alive,
                    }),
                    shared: Rc::new(Shared {
                        meter: RefCell::new(meter),
                        io: io.clone(),
                        #[cfg(feature = "chord")]
                        progress: agent.progress,
                        stop,
                        note: agent.note,
                        media,
                        context: agent.context,
                        last_context: Cell::new(None),
                        usage: Cell::new(None),
                        controls: Cell::new(None),
                        model: Cell::new(None),
                        emit: Box::new(emit),
                        reason: Cell::new(Stop::Replay),
                        verification_failed: Cell::new(false),
                    }),
                };
                let output = match input {
                    Some(input) => h.ask(&key, &engine.request, &input, &engine)?,
                    None => {
                        h.run_expected(&key, &engine.request, &engine)?
                            .ok_or(Error::QueueChanged)?
                            .output
                    }
                };
                Ok(Reply {
                    output,
                    controls: engine.shared.controls.take(),
                    model: engine.shared.model.take(),
                    usage: engine.shared.usage.get(),
                    stop: engine.shared.reason.get(),
                    verification_failed: engine.shared.verification_failed.get(),
                })
            });
            #[cfg(feature = "chord")]
            worker.finish(&result);
            Box::new(move || {
                let _ = tx_reply.send(result);
            })
        })
    };

    dispatch(pool, slot_key, target, make_work)?;

    Ok(Job {
        #[cfg(feature = "chord")]
        metrics,
        #[cfg(feature = "chord")]
        observer,
        cancel: super::CancelOnDrop(cancel_handle),
        steering,
        rx: rx_reply,
    })
}

fn run_pool_worker(
    pool: Weak<PoolInner>,
    slot_key: SlotKey,
    slot_id: u64,
    idle_timeout: Duration,
    mut rx: mpsc::UnboundedReceiver<WorkerCmd>,
    first: TurnWork,
    exited: Arc<ExitLatch>,
) {
    let io = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => Rc::new(rt),
        Err(_) => {
            if let Some(p) = pool.upgrade() {
                p.remove_on_exit(&slot_key, slot_id);
            }
            exited.signal();
            return;
        }
    };
    let warm: Rc<RefCell<Option<WarmConnection>>> = Rc::new(RefCell::new(None));
    let mut next_work = Some(first);

    loop {
        let publish = next_work.take().map(|work| work(&io, &warm));
        let has_warm = warm.borrow().is_some();
        let keep_waiting = pool
            .upgrade()
            .is_some_and(|p| p.finish_turn(&slot_key, slot_id, has_warm));
        if let Some(publish) = publish {
            publish();
        }
        if !keep_waiting {
            break;
        }

        let event = io.block_on(async {
            if idle_timeout.is_zero() {
                return IdleEvent::Timeout;
            }
            tokio::select! {
                biased;
                cmd = rx.recv() => match cmd {
                    Some(cmd) => IdleEvent::Cmd(cmd),
                    None => IdleEvent::Closed,
                },
                _ = tokio::time::sleep(idle_timeout) => IdleEvent::Timeout,
            }
        });

        match event {
            IdleEvent::Cmd(WorkerCmd::Run(work)) => {
                next_work = Some(work);
            }
            IdleEvent::Cmd(WorkerCmd::Disconnect) | IdleEvent::Closed => break,
            IdleEvent::Timeout => {
                let expired = pool
                    .upgrade()
                    .is_none_or(|p| p.try_expire_idle(&slot_key, slot_id));
                if expired {
                    break;
                }
                // A concurrent turn was enqueued right as the timer expired; receive it now.
                match io.block_on(rx.recv()) {
                    Some(WorkerCmd::Run(work)) => {
                        next_work = Some(work);
                    }
                    Some(WorkerCmd::Disconnect) | None => break,
                }
            }
        }
    }

    if let Some(conn) = warm.borrow_mut().take() {
        let _ = io.block_on(conn.disconnect());
    }
    if let Some(p) = pool.upgrade() {
        p.remove_on_exit(&slot_key, slot_id);
    }
    exited.signal();
}

pub(super) async fn disconnect_raw(conn: RawConnection) -> Result<(), ClientError> {
    conn.disconnect().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{Scope, Setting};

    #[test]
    fn codex_fingerprint_distinguishes_runtime_settings() {
        let dir = tempfile::tempdir().unwrap();
        let prog = dir.path().join("codex");
        let make = |write: bool, ask: bool, plan: bool, model: Option<&str>, review: bool| {
            let mut cfg = codex::Config::default();
            cfg.program = prog.clone();
            cfg.sandbox = if write {
                codex::Sandbox::WorkspaceWrite
            } else {
                codex::Sandbox::ReadOnly
            };
            cfg.approval = if ask {
                codex::ApprovalPolicy::OnRequest
            } else {
                codex::ApprovalPolicy::Never
            };
            if plan {
                cfg.collaboration_mode = Some(codex::CollaborationMode::Plan);
            }
            cfg.model = model.map(str::to_owned);
            let agent = Agent::codex(Scope::Account("acct"), cfg).unwrap();
            let cb = Callbacks {
                review_codex: review,
                ..Default::default()
            };
            fingerprint(&agent.launch, agent.profile(), dir.path(), &cb).unwrap()
        };
        let base = make(false, false, false, None, false);
        assert_eq!(base, make(false, false, false, None, false));
        assert_ne!(base, make(true, false, false, None, false));
        assert_ne!(base, make(false, true, false, None, false));
        assert_ne!(base, make(false, false, true, None, false));
        assert_ne!(base, make(false, false, false, Some("big"), false));
        assert_ne!(base, make(false, false, false, None, true));
    }

    #[test]
    fn acp_fingerprint_distinguishes_policy_and_ignores_dynamic_settings() {
        let dir = tempfile::tempdir().unwrap();
        let prog = dir.path().join("acp");
        let make = |mode: stdio::PermissionMode, settings: Vec<Setting>| {
            let opts = stdio::SessionOptions {
                permissions: stdio::Permissions::new(mode),
                ..Default::default()
            };
            let agent = Agent::acp(
                Scope::Account("acct"),
                "peer",
                prog.clone(),
                vec!["--acp".into()],
                opts,
            )
            .unwrap()
            .with_acp_settings(settings)
            .unwrap();
            fingerprint(
                &agent.launch,
                agent.profile(),
                dir.path(),
                &Callbacks::default(),
            )
            .unwrap()
        };
        let manual = make(stdio::PermissionMode::Manual, vec![]);
        let manual_with_setting = make(
            stdio::PermissionMode::Manual,
            vec![Setting::Select("llm".into(), "big".into())],
        );
        let auto = make(stdio::PermissionMode::Auto, vec![]);
        assert_eq!(manual, manual_with_setting);
        assert_ne!(manual, auto);
    }

    #[test]
    fn custom_preinstalled_callbacks_opt_out_of_pooling() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = codex::Config::default();
        cfg.program = dir.path().join("codex");
        cfg = cfg.with_reviewer(|_| async { false });
        let agent = Agent::codex(Scope::Account("acct"), cfg).unwrap();
        assert!(
            fingerprint(
                &agent.launch,
                agent.profile(),
                dir.path(),
                &Callbacks::default(),
            )
            .is_none()
        );
    }
}
