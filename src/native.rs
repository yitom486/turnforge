//! Native turn execution, supporting both one-shot workers and managed persistent pools.
mod connection;
mod controls;
mod history;
pub(crate) mod input;
pub(crate) mod interaction;
pub(crate) mod metrics;
mod pool;
#[cfg(feature = "chord")]
pub use metrics::{MetricsObserver, ToolTiming, TurnMetrics};
pub use pool::{PoolConfig, PoolStats, SessionPool};
#[cfg(feature = "chord")]
pub(crate) mod progress;
use crate::{
    Claim, Harness, Key, TraceContext,
    ports::{self, ExecutionStore},
};
pub use acp_client::{
    Error as ClientError, OpenMode,
    adapters::{
        codex,
        elicitation::{UrlDecision, UrlRequest},
        mcp,
        runtime::find_program,
        stdio,
    },
};
pub use agent_client_protocol::v1::schema::{
    ElicitationMode, ElicitationPropertySchema, ElicitationSchema, PermissionOptionKind,
};
use controls::AcpSetup;
pub use controls::{AcpControls, Probe, Setting, ToolEvent, ToolState};
pub use interaction::{Decision, Interaction};
#[cfg(feature = "chord")]
pub use progress::{Phase, TurnObserver};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    thread,
};
use tokio::sync::{oneshot, watch};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Ledger(#[from] crate::Error),
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("queue head changed")]
    QueueChanged,
    #[error("worker stopped before returning a receipt")]
    WorkerStopped,
    #[error("worker startup failed")]
    Startup(#[from] std::io::Error),
}
impl ports::RuntimeError for Error {
    fn is_cancelled(&self) -> bool {
        matches!(self, Self::Client(ClientError::Cancelled))
    }
}

/// Use a stable non-secret identifier for the authenticated account and native storage root.
/// Legacy mode is only for already verified ForgeDesk profiles, which lacked these fields.
pub enum Scope<'a> {
    Account(&'a str),
    LegacyForgeDesk,
}

enum Launch {
    Codex(Box<codex::Config>),
    Acp(Box<AcpSetup>),
}

type QueueClaim = Box<dyn Fn(&str) + Send>;

/// Single-use launch configuration. Only pass trusted absolute executable paths.
pub struct Agent {
    #[cfg(feature = "chord")]
    progress: progress::Progress,
    claim: Option<QueueClaim>,
    context: Option<Box<dyn Fn(u64, u64) + Send>>,
    profile: String,
    launch: Launch,
    callbacks: interaction::Callbacks,
    note: fn(Stop) -> String,
}

impl Agent {
    pub fn codex(scope: Scope<'_>, config: codex::Config) -> Result<Self, Error> {
        // Native plan mode can use the server's current model and an explicit effort.
        if config.effort.is_some()
            && config.model.is_none()
            && !matches!(
                config.collaboration_mode,
                Some(codex::CollaborationMode::Plan)
            )
        {
            return Err(ClientError::Configuration.into());
        }
        let profile = profile(scope, "codex-app-server", &config.program, &[])?;
        Ok(Self {
            profile,
            #[cfg(feature = "chord")]
            progress: Default::default(),
            note: default_note,
            claim: None,
            context: None,
            launch: Launch::Codex(Box::new(config)),
            callbacks: Default::default(),
        })
    }
    pub fn acp(
        scope: Scope<'_>,
        id: &str,
        program: PathBuf,
        args: Vec<String>,
        options: stdio::SessionOptions,
    ) -> Result<Self, Error> {
        if id.is_empty() || id.trim() != id || id.len() > 256 || id.contains('\0') {
            return Err(ClientError::Configuration.into());
        }
        Self::acp_route(
            scope,
            &format!("acp:{id}"),
            stdio::AcpAgentConfig::new(program).args(args),
            options,
            Default::default(),
        )
    }

    pub(crate) fn acp_route(
        scope: Scope<'_>,
        engine: &str,
        config: stdio::AcpAgentConfig,
        options: stdio::SessionOptions,
        dialect: crate::runtime::Dialect,
    ) -> Result<Self, Error> {
        if config.arguments().iter().any(|arg| arg.contains('\0')) {
            return Err(ClientError::Configuration.into());
        }
        let profile = profile(scope, engine, config.command(), config.arguments())?;
        Ok(Self {
            profile,
            #[cfg(feature = "chord")]
            progress: Default::default(),
            note: default_note,
            claim: None,
            context: None,
            launch: Launch::Acp(Box::new(AcpSetup {
                dialect,
                config,
                options,
                settings: Vec::new(),
            })),
            callbacks: Default::default(),
        })
    }

    /// Override environment variables on this CLI child only. Values are not
    /// part of the durable account identifier or the serialized turn history.
    pub fn with_environment(
        mut self,
        vars: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self, Error> {
        if vars.iter().any(|(name, value)| {
            name.is_empty() || name.contains(['=', '\0']) || value.contains('\0')
        }) {
            return Err(ClientError::Configuration.into());
        }
        if !vars.is_empty() {
            match &mut self.launch {
                Launch::Codex(config) => config.environment.extend(vars.clone()),
                Launch::Acp(setup) => setup.config = setup.config.clone().envs(vars),
            }
        }
        Ok(self)
    }

    /// Customize the receipt note for nonstandard stops. Blank notes use a stable fallback.
    pub fn with_stop_note(mut self, note: fn(Stop) -> String) -> Self {
        self.note = note;
        self
    }

    /// Best-effort context occupancy (used, capacity). Updates can coalesce.
    /// Never add these gauges to billable tokens. Keep the sink nonblocking.
    pub fn with_context(mut self, send: impl Fn(u64, u64) + Send + 'static) -> Self {
        self.context = Some(Box::new(send));
        self
    }

    /// Deliver the actual text of a matching queue head before opening the CLI.
    /// No callback on a mismatch, direct send or replay. This is not delivery confirmation.
    pub fn with_queue_claim(mut self, claimed: impl Fn(&str) + Send + 'static) -> Self {
        self.claim = Some(Box::new(claimed));
        self
    }

    /// Use the identical profile for explicit Harness::enqueue operations.
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// The key's workspace is the absolute working directory. The store is opened on
    /// the worker. Keep the per-turn stream callback nonblocking. A replay is silent.
    pub fn start<S: ExecutionStore>(
        self,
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
        let (tx, rx) = oneshot::channel();
        let (cancel, stop) = watch::channel(false);
        let (steering, receiver) = match self.launch {
            Launch::Codex(_)
                if matches!(submission, Submission::Text(_) | Submission::QueueHead) =>
            {
                let (s, r) = codex::steering();
                (Some(s), Some(r))
            }
            _ => (None, None),
        };
        #[cfg(feature = "chord")]
        let observer = self.progress.observer();
        let meter = metrics::Meter::new();
        #[cfg(feature = "chord")]
        let metrics = meter.observer();
        let cancel = CancelHandle {
            signal: cancel,
            #[cfg(feature = "chord")]
            progress: self.progress.clone(),
        };
        let trace = TraceContext::capture();
        thread::Builder::new()
            .name("turnforge-native".into())
            .spawn(move || {
                #[cfg(feature = "chord")]
                let worker = progress::Worker(self.progress.clone());
                let result = trace.in_scope(|| {
                    let (input, media) = input::prepare(submission)?;
                    let mut h = store()?;
                    let engine = Engine {
                        profile: self.profile,
                        claim: if input.is_none() { self.claim } else { None },
                        cwd,
                        request,
                        launch: RefCell::new(Some((self.launch, self.callbacks, receiver))),
                        pool: None,
                        shared: Rc::new(Shared {
                            meter: RefCell::new(meter),
                            io: Rc::new(
                                tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()?,
                            ),
                            #[cfg(feature = "chord")]
                            progress: self.progress,
                            stop,
                            note: self.note,
                            media,
                            context: self.context,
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
                let _ = tx.send(result);
            })?;
        Ok(Job {
            #[cfg(feature = "chord")]
            metrics,
            #[cfg(feature = "chord")]
            observer,
            cancel: CancelOnDrop(cancel),
            steering,
            rx,
        })
    }

    /// Like [`Self::start`], reusing a warm persistent connection in `pool` when the logical key,
    /// profile, bound native thread ID, and runtime configuration match. Preserves identical
    /// receipt, queue-claim, interaction, steering, and cancellation boundaries.
    pub fn start_pooled<S: ExecutionStore>(
        self,
        pool: &SessionPool,
        store: impl FnOnce() -> crate::Result<Harness<S>> + Send + 'static,
        key: Key,
        request: String,
        submission: Submission,
        emit: impl Fn(&str) + Send + 'static,
    ) -> Result<Job, Error> {
        pool::start_pooled(self, pool, store, key, request, submission, emit)
    }
}

fn profile(
    scope: Scope<'_>,
    engine: &str,
    program: &std::path::Path,
    args: &[String],
) -> Result<String, Error> {
    if !program.is_absolute() || program.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(ClientError::Configuration.into());
    }
    let mut hash = Sha256::new();
    hash.update(program.as_os_str().as_encoded_bytes());
    for arg in args {
        hash.update([0]);
        hash.update(arg.as_bytes());
    }
    match scope {
        Scope::LegacyForgeDesk if engine == "codex-app-server" => Ok(engine.into()),
        Scope::LegacyForgeDesk => Ok(format!("{engine}:{:x}", hash.finalize())),
        Scope::Account(id) if !id.trim().is_empty() => {
            let mut scoped = Sha256::new();
            scoped.update(hash.finalize());
            scoped.update(id.as_bytes());
            Ok(format!("native:{engine}:{:x}", scoped.finalize()))
        }
        _ => Err(ClientError::Configuration.into()),
    }
}

pub enum Submission {
    Text(String),
    /// One in-memory snapshot. Only its metadata is appended to the input receipt.
    Media {
        text: String,
        attachment: crate::Attachment,
    },
    /// Ordered direct media. The receipt stores only metadata, never the payloads.
    Attachments {
        text: String,
        attachments: Vec<crate::Attachment>,
    },
    /// Run only the expected request ID. Input comes exclusively from the store.
    QueueHead,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Stop {
    /// The existing ledger only stores output. Never infer the stop reason from text.
    Replay,
    EndTurn,
    NoText,
    Refusal,
    MaxTokens,
    MaxTurnRequests,
}
impl Stop {
    pub(crate) fn annotate(
        reason: stdio::StopReason,
        output: &mut String,
        note: fn(Self) -> String,
    ) -> Result<Self, ClientError> {
        let stop = match reason {
            stdio::StopReason::EndTurn if output.trim().is_empty() => Self::NoText,
            stdio::StopReason::EndTurn => return Ok(Self::EndTurn),
            stdio::StopReason::Refusal => Self::Refusal,
            stdio::StopReason::MaxTokens => Self::MaxTokens,
            stdio::StopReason::MaxTurnRequests => Self::MaxTurnRequests,
            stdio::StopReason::Cancelled => return Err(ClientError::Cancelled),
            _ => return Err(ClientError::TurnFailed),
        };
        // Annotate only the stored output. Never mix notes into streamed text.
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        let note = note(stop);
        output.push_str("> TurnForge · ");
        output.push_str(&if note.trim().is_empty() {
            default_note(stop)
        } else {
            note
        });
        Ok(stop)
    }
}
pub(crate) fn default_note(stop: Stop) -> String {
    match stop {
        Stop::Refusal => "The agent declined this request.",
        Stop::MaxTokens => "The response reached the token limit.",
        Stop::MaxTurnRequests => "The turn reached the request limit.",
        _ => "The turn ended without text.",
    }
    .to_owned()
}

#[derive(Debug)]
pub struct Reply {
    /// New ACP snapshot, absent on replay or for a native Codex thread.
    pub controls: Option<AcpControls>,
    /// Confirmed by the opened Codex connection, absent on replay.
    pub model: Option<String>,
    /// Final-only information. Historical replays have no new usage.
    pub usage: Option<(crate::UsageScope, crate::UsageSnapshot)>,
    pub output: String,
    pub stop: Stop,
    pub verification_failed: bool,
}

/// Dropping the handle requests cancellation without joining the UI thread.
/// Await finish to observe cleanup. Lost results must be reconciled in the store.
#[must_use]
pub struct Job {
    #[cfg(feature = "chord")]
    metrics: MetricsObserver,
    #[cfg(feature = "chord")]
    observer: TurnObserver,
    cancel: CancelOnDrop,
    pub steering: Option<codex::Steering>,
    rx: oneshot::Receiver<Result<Reply, Error>>,
}
/// A signal scoped to this single execution. It cannot confirm termination.
#[derive(Clone)]
pub struct CancelHandle {
    signal: watch::Sender<bool>,
    #[cfg(feature = "chord")]
    progress: progress::Progress,
}
impl CancelHandle {
    pub fn cancel(&self) {
        #[cfg(feature = "chord")]
        self.progress.stopping();
        self.signal.send_replace(true);
    }
}
impl Job {
    /// Read-only numeric snapshots and terminal tool timings for this job.
    #[cfg(feature = "chord")]
    pub fn metrics(&self) -> MetricsObserver {
        self.metrics.clone()
    }

    /// Pass a clone to each authorized window. No approval or control capability.
    #[cfg(feature = "chord")]
    pub fn observer(&self) -> TurnObserver {
        self.observer.clone()
    }

    /// Clone before moving the job into a task that awaits finish().
    pub fn cancellation(&self) -> CancelHandle {
        self.cancel.0.clone()
    }
    pub fn cancel(&self) {
        self.cancel.0.cancel();
    }
    pub async fn finish(mut self) -> Result<Reply, Error> {
        (&mut self.rx).await.map_err(|_| Error::WorkerStopped)?
    }
    /// For synchronous worker threads outside a Tokio runtime.
    pub fn wait(self) -> Result<Reply, Error> {
        self.rx.blocking_recv().map_err(|_| Error::WorkerStopped)?
    }
}
struct CancelOnDrop(CancelHandle);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct Shared {
    meter: RefCell<metrics::Meter>,
    #[cfg(feature = "chord")]
    progress: progress::Progress,
    io: Rc<tokio::runtime::Runtime>,
    stop: watch::Receiver<bool>,
    emit: Box<dyn Fn(&str)>,
    media: Option<input::Media>,
    context: Option<Box<dyn Fn(u64, u64) + Send>>,
    last_context: Cell<Option<(u64, u64)>>,
    controls: Cell<Option<AcpControls>>,
    model: Cell<Option<String>>,
    usage: Cell<Option<(crate::UsageScope, crate::UsageSnapshot)>>,
    note: fn(Stop) -> String,
    reason: Cell<Stop>,
    verification_failed: Cell<bool>,
}
struct Engine {
    claim: Option<QueueClaim>,
    profile: String,
    cwd: PathBuf,
    request: String,
    launch: RefCell<
        Option<(
            Launch,
            interaction::Callbacks,
            Option<codex::SteeringReceiver>,
        )>,
    >,
    pool: Option<pool::PoolContext>,
    shared: Rc<Shared>,
}
impl ports::Runtime for Engine {
    type Error = Error;
    type Session = connection::Session;
    fn profile(&self) -> &str {
        &self.profile
    }
    fn check_cancelled(&self) -> Result<(), Error> {
        if *self.shared.stop.borrow() {
            Err(ClientError::Cancelled.into())
        } else {
            Ok(())
        }
    }
    fn open_turn(&self, claim: &Claim) -> Result<Self::Session, Error> {
        if claim.request != self.request {
            return Err(Error::QueueChanged);
        }
        if !claim.images.is_empty() {
            return Err(ClientError::InvalidBlock.into());
        }
        if self.shared.media.is_none() {
            input::check_text(&claim.input)?;
        }
        if let Some(claimed) = &self.claim {
            claimed(&claim.input);
        }
        let session = self.open(claim.resume.as_deref());
        #[cfg(feature = "chord")]
        if session.is_err() {
            self.shared.progress.open_failed();
        }
        session
    }
    fn open(&self, resume: Option<&str>) -> Result<Self::Session, Error> {
        self.check_cancelled()?;
        let (launch, mut callbacks, steer) =
            self.launch.take().ok_or(ClientError::SessionClosed)?;
        if let Some(capture) = &callbacks.capture {
            capture.prepare(&self.cwd, &mut callbacks.tools);
        }
        let mode = resume.map_or(OpenMode::New, OpenMode::RestoreOnly);
        match &self.pool {
            Some(pool) => self.shared.io.block_on(connection::open_pooled(
                pool,
                launch,
                callbacks,
                &self.cwd,
                mode,
                steer,
                self.shared.clone(),
            )),
            None => self.shared.io.block_on(connection::open_one_shot(
                launch,
                callbacks,
                &self.cwd,
                mode,
                steer,
                self.shared.clone(),
            )),
        }
    }
}
