//! No global subscriber or exporter. Hosts decide how to collect events.
use crate::{Error, Result, StepClaim};
use std::time::Instant;
use tracing::field::Empty;

/// The current tracing subscriber and span, captured once per host operation.
/// Pass this to local worker threads or tasks. Retaining it beyond the operation
/// can delay span completion. It carries no execution or authorization state.
///
/// ```
/// use turnforge::TraceContext;
/// let trace = TraceContext::capture();
/// std::thread::spawn(move || trace.in_scope(|| tracing::info!("worker started")))
///     .join().unwrap();
/// ```
#[derive(Clone)]
pub struct TraceContext {
    span: tracing::Span,
    dispatcher: tracing::Dispatch,
}

impl TraceContext {
    /// Capture on the caller's thread before dispatch.
    pub fn capture() -> Self {
        Self::for_span(tracing::Span::current())
    }

    pub(crate) fn for_span(span: tracing::Span) -> Self {
        Self {
            span,
            dispatcher: tracing::dispatcher::get_default(Clone::clone),
        }
    }

    /// Enter the captured context for synchronous work, restoring the
    /// worker's previous subscriber and span when the closure exits.
    pub fn in_scope<T>(&self, work: impl FnOnce() -> T) -> T {
        tracing::dispatcher::with_default(&self.dispatcher, || self.span.in_scope(work))
    }

    /// Enter the captured context for each poll, including after a task moves
    /// between executor threads. Use this for futures instead of `in_scope`.
    pub fn bind<F: Future>(self, future: F) -> impl Future<Output = F::Output> {
        use tracing::{Instrument, instrument::WithSubscriber};
        future
            .instrument(self.span)
            .with_subscriber(self.dispatcher)
    }
}

/// Write the same values to the span and to its existing completion event.
pub(crate) fn finish(span: &tracing::Span, started: Instant, outcome: &'static str) -> u64 {
    let elapsed_ms = started.elapsed().as_millis() as u64;
    span.record("outcome", outcome);
    span.record("elapsed_ms", elapsed_ms);
    elapsed_ms
}

#[cfg(feature = "acp-runtime")]
pub(crate) fn observe<T>(
    operation: &'static str,
    shared: bool,
    execute: impl FnOnce() -> std::result::Result<(T, &'static str), crate::acp::AcpError>,
) -> std::result::Result<T, crate::acp::AcpError> {
    use crate::acp::AcpError;
    let span = tracing::info_span!(target: "turnforge::acp", "acp.turn",
        operation, shared, outcome = Empty, elapsed_ms = Empty
    );
    let _entered = span.enter();
    let started = Instant::now();
    let result = execute();
    let outcome = match &result {
        Ok((_, label)) => *label,
        Err(AcpError::Cancelled | AcpError::Ledger(crate::Error::Cancelled)) => "cancelled",
        Err(AcpError::Ledger(crate::Error::Pending)) => "pending",
        Err(AcpError::Ledger(_)) => "ledger_error",
        Err(AcpError::Engine(_)) => "engine_error",
        Err(AcpError::Incomplete(_)) => "incomplete",
        Err(AcpError::SingleSession) => "unsupported",
    };
    let elapsed_ms = finish(&span, started, outcome);
    tracing::info!(target: "turnforge::acp", operation, shared, outcome, elapsed_ms);
    result.map(|(value, _)| value)
}

/// Native host runtimes may have arbitrary errors. Never format them or log
/// request identifiers, prompt text, account names or native thread IDs.
pub(crate) fn runtime_turn<T, E: crate::ports::RuntimeError>(
    operation: &'static str,
    execute: impl FnOnce() -> std::result::Result<(T, &'static str), E>,
) -> std::result::Result<T, E> {
    let span = tracing::info_span!(target: "turnforge::runtime", "runtime.turn",
        operation, outcome = Empty, elapsed_ms = Empty
    );
    let _guard = span.enter();
    let started = Instant::now();
    let result = execute();
    let outcome = match &result {
        Ok((_, label)) => *label,
        Err(error) if error.is_cancelled() => "cancelled",
        Err(_) => "error",
    };
    let elapsed_ms = finish(&span, started, outcome);
    tracing::info!(target: "turnforge::runtime", operation, outcome, elapsed_ms);
    result.map(|(value, _)| value)
}

/// Counts of distinct tool calls observed in one turn. Missing terminal events
/// stay unresolved, even after a successful response. Overlapping times add.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolStats {
    pub observed: u64,
    pub completed: u64,
    pub failed: u64,
    pub timed: u64,
    /// Local time between observed in-progress and terminal updates.
    pub elapsed_ms: Option<u64>,
    /// The observer lost events or reached its correlation limit.
    pub partial: bool,
}

impl ToolStats {
    pub fn unresolved(self) -> u64 {
        self.observed
            .saturating_sub(self.completed)
            .saturating_sub(self.failed)
    }

    /// Aggregate metadata only. No native IDs, names, arguments or output.
    pub fn record(self) {
        tracing::info!(target: "turnforge::runtime", operation = "tools",
            observed = self.observed, completed = self.completed, failed = self.failed,
            unresolved = self.unresolved(), timed = self.timed, elapsed_ms = self.elapsed_ms,
            partial = self.partial);
    }
}

/// How the engine counted the tokens. Context occupancy is always a gauge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageScope {
    /// Counts for this turn only, with a known boundary.
    Turn,
    /// Cumulative counters for the entire native session.
    Session,
    /// Most recent model invocation, possibly one of several within a turn.
    LastCall,
    /// The engine does not specify a counting interval.
    Snapshot,
}

/// Numeric fields supplied by the engine. Absent measurements remain unknown.
#[derive(Debug, Default, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    /// Already included in an engine's output when that engine reports inclusive totals.
    pub reasoning_tokens: Option<i64>,
    pub cached_read_tokens: Option<i64>,
    pub cached_write_tokens: Option<i64>,
    pub context_used: Option<i64>,
    pub context_limit: Option<i64>,
    pub cost_usd: Option<f64>,
}

impl UsageSnapshot {
    /// Emit one final measurement from within a host's Session::run.
    /// Unknown or invalid measurements are omitted. No global subscriber
    /// is installed and the snapshot is never added to execution receipts.
    pub fn record(self, scope: UsageScope) {
        if let Some(usage) = self.valid() {
            let scope = match scope {
                UsageScope::Turn => "turn",
                UsageScope::Session => "session",
                UsageScope::LastCall => "last_call",
                UsageScope::Snapshot => "snapshot",
            };
            usage.emit(scope, false);
        }
    }

    fn valid(self) -> Option<Self> {
        let count = |n: Option<i64>| n.filter(|v| *v >= 0);
        let clean = Self {
            input_tokens: count(self.input_tokens),
            output_tokens: count(self.output_tokens),
            total_tokens: count(self.total_tokens),
            reasoning_tokens: count(self.reasoning_tokens),
            cached_read_tokens: count(self.cached_read_tokens),
            cached_write_tokens: count(self.cached_write_tokens),
            context_used: count(self.context_used),
            context_limit: count(self.context_limit),
            cost_usd: self.cost_usd.filter(|v| v.is_finite() && *v >= 0.0),
        };
        (clean != Self::default()).then_some(clean)
    }

    fn emit(self, scope: &'static str, acp: bool) {
        let Self {
            input_tokens,
            output_tokens,
            total_tokens,
            reasoning_tokens,
            cached_read_tokens,
            cached_write_tokens,
            context_used,
            context_limit,
            cost_usd,
        } = self;
        if acp {
            tracing::info!(target: "turnforge::acp", operation = "usage", scope,
                input_tokens, output_tokens, total_tokens, reasoning_tokens, cached_read_tokens,
                cached_write_tokens, context_used, context_limit, cost_usd);
        } else {
            tracing::info!(target: "turnforge::runtime", operation = "usage", scope,
                input_tokens, output_tokens, total_tokens, reasoning_tokens, cached_read_tokens,
                cached_write_tokens, context_used, context_limit, cost_usd);
        }
    }
}

/// AgentPools selects one snapshot. Never add stream deltas to it.
#[cfg(feature = "acp-runtime")]
pub(crate) fn acp_usage(usage: &serde_json::Value) -> Option<UsageSnapshot> {
    let count = |key: &str| usage.get(key)?.as_i64().filter(|n| *n >= 0);
    let usage = UsageSnapshot {
        input_tokens: count("inputTokens"),
        output_tokens: count("outputTokens"),
        total_tokens: count("totalTokens"),
        reasoning_tokens: count("reasoningTokens"),
        cached_read_tokens: count("cachedReadTokens"),
        cached_write_tokens: count("cachedWriteTokens"),
        context_used: count("usedTokens").or_else(|| count("used")),
        context_limit: count("maxTokens").or_else(|| count("size")),
        cost_usd: usage.get("costUsd").and_then(|v| v.as_f64()),
    }
    .valid()?;
    usage.emit("snapshot", true);
    Some(usage)
}

pub(crate) fn operation<T>(op: &'static str, execute: impl FnOnce() -> Result<T>) -> Result<T> {
    let span = tracing::info_span!(target: "turnforge::workflow", "workflow.operation",
        op, trace_id = Empty, retry_ms = Empty, outcome = Empty, elapsed_ms = Empty
    );
    let _guard = span.enter();
    let started = Instant::now();
    let result = execute();
    let outcome = match &result {
        Ok(_) => "ok",
        Err(Error::BudgetExhausted) => "budget_exhausted",
        Err(Error::Timeout) => "timeout",
        Err(Error::Pending) => "pending",
        Err(Error::RetryDeferred { .. }) => "deferred",
        Err(Error::RetryableNoEffect) => "retryable_no_effect",
        Err(Error::Stale) => "stale",
        Err(Error::Cancelled) => "cancelled",
        Err(Error::Abandoned) => "abandoned",
        Err(_) => "error",
    };
    let elapsed_ms = finish(&span, started, outcome);
    tracing::info!(target: "turnforge::workflow", op, outcome, elapsed_ms);
    result
}

pub(crate) fn attempt(claim: &StepClaim) -> tracing::Span {
    tracing::info_span!(target: "turnforge::workflow", "workflow.attempt",
        trace_id = %claim.trace_id, position = claim.position, attempt = claim.attempt
    )
}
