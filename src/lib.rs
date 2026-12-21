#![cfg_attr(feature = "sqlite", doc = include_str!("../README.md"))]
mod adapters;
mod application;
#[cfg(feature = "chord")]
pub mod chord;
#[cfg(feature = "code-mode")]
pub mod code_mode;
mod domain;
#[cfg(feature = "durable-effects")]
pub mod durable;
mod image;
pub use image::{Attachment, Image, ImageRef, MAX_IMAGE_BYTES, MAX_IMAGES};
pub mod memory;
#[cfg(feature = "native")]
pub mod native;
mod parts;
pub use parts::{ChangeKind, ToolKind, ToolOutcome, TurnDiff, TurnPart, TurnParts};
mod policy;
mod receipt;
#[cfg(feature = "native")]
pub mod runtime;
#[cfg(feature = "native")]
pub mod tracked;
pub use receipt::{DispatchStage, NativeTurn, PendingTurn, TurnEvidence, TurnOutcome};
pub mod ports;
#[cfg(feature = "session-controls")]
pub mod session_controls;
mod telemetry;
pub use agentpools::{CancelRegistration, CancellationToken};
pub use policy::{Allowance, Attempt, WorkflowPolicy, WorkflowUsage};
pub use telemetry::{ToolStats, TraceContext, UsageScope, UsageSnapshot};
mod workflow;
pub use workflow::{
    Checkpoint, Evidence, PendingStep, Step, StepAction, StepClaim, StepResult, Task,
    UnfinishedWorkflow,
};

#[cfg(feature = "acp-runtime")]
pub use adapters::acp;
#[cfg(feature = "mcp")]
pub use adapters::mcp;
#[cfg(feature = "sqlite")]
pub use adapters::sqlite::SqliteStore;
pub(crate) use domain::validate;
pub use domain::{
    Channel, Claim, HistoryHit, HistoryPage, Key, Pending, SessionSummary, Start, State, Ticket,
    Turn, TurnCounts, Unfinished,
};

/// Application entry point. The default adapter preserves Harness::open(path).
#[cfg(feature = "sqlite")]
pub type Harness<S = SqliteStore> = application::Harness<S>;
#[cfg(not(feature = "sqlite"))]
pub use application::Harness;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("workflow budget exhausted")]
    BudgetExhausted,
    #[error("retry deferred until {until_ms} ms since Unix epoch")]
    RetryDeferred { until_ms: i64 },
    #[error("attempt exceeded its deadline")]
    Timeout,
    #[error("transient failure, execution stopped without side effects")]
    RetryableNoEffect,
    #[error("task dependencies must be unique, known and acyclic")]
    InvalidDependencies,
    #[error("multiple active steps, use pending_steps")]
    MultiplePending,
    #[error("workflow not found")]
    WorkflowMissing,
    #[error("workflow id was already used with a different plan")]
    PlanConflict,
    #[error("identifier or text is empty, malformed, or too long")]
    Invalid,
    #[error("access denied")]
    Denied,
    #[error("memory requires a completed source turn")]
    MissingSource,
    #[error("not a supported harness database")]
    DatabaseFormat,
    #[error("request id was used with a different input")]
    Conflict,
    #[error("an unresolved turn exists for this conversation")]
    Pending,
    #[error("this request was abandoned and cannot be replayed")]
    Abandoned,
    #[error("the request was cancelled")]
    Cancelled,
    #[error("the session belongs to a different runtime profile")]
    RuntimeMismatch,
    #[error("native thread changed or already belongs to another conversation")]
    ThreadMismatch,
    #[error("stale ticket or illegal turn transition")]
    Stale,
    #[error("backend failure: {0}")]
    Backend(#[from] Box<dyn std::error::Error + Send + Sync>),
    #[cfg(feature = "sqlite")]
    #[error("storage failure: {0}")]
    Storage(#[from] rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(feature = "sqlite")]
impl Harness<SqliteStore> {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        Ok(Self::with_store(SqliteStore::open(path)?))
    }
}
