//! Storage-independent input validation and use cases.
mod attempt;
mod execution;
mod memory;
mod scheduler;
mod workflow;

use crate::{
    Channel, Claim, Error, Key, Pending, Result, Start, State, Ticket, Turn, TurnCounts,
    Unfinished,
    ports::{ConversationStore, ExecutionStore},
    validate,
};

pub struct Harness<S> {
    store: S,
}

impl<S> Harness<S> {
    pub fn with_store(store: S) -> Self {
        Self { store }
    }
}

pub(crate) fn validate_request(
    key: &Key,
    profile: &str,
    request: &str,
    input: &str,
    images: &[crate::Image],
) -> Result<()> {
    validate(&key.parts())?;
    validate(&[profile, request])?;
    crate::image::validate_images(images)?;
    if input.trim().is_empty() && images.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(())
}

impl<S: ExecutionStore> Harness<S> {
    /// Reserve a direct turn, or replay its completed receipt.
    pub fn begin(&mut self, key: &Key, runtime: &str, request: &str, input: &str) -> Result<Start> {
        self.begin_with_images(key, runtime, request, input, &[])
    }

    pub fn begin_with_images(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
        images: &[crate::Image],
    ) -> Result<Start> {
        validate_request(key, runtime, request, input, images)?;
        self.store.begin(key, runtime, request, input, images)
    }

    /// Claim one queued request. Never take over a live or ambiguous dispatch by timeout.
    pub fn claim_next(&mut self, key: &Key, runtime: &str) -> Result<Option<Claim>> {
        validate(&key.parts())?;
        validate(&[runtime])?;
        self.store.claim_next(key, runtime)
    }

    /// None means the queue is empty or the requested entry is not first.
    pub fn claim_expected(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
    ) -> Result<Option<Claim>> {
        validate(&key.parts())?;
        validate(&[runtime, request])?;
        self.store.claim_expected(key, runtime, request)
    }

    pub fn bind(&mut self, ticket: &Ticket, thread: &str) -> Result<()> {
        validate(&[thread])?;
        self.store.bind(ticket, thread)
    }

    pub fn complete(&mut self, ticket: &Ticket, output: &str) -> Result<()> {
        if output.trim().is_empty() {
            return Err(Error::Invalid);
        }
        self.store.complete(ticket, output)
    }

    /// Commit the final reply together with the owner's typed display records.
    pub fn complete_with_parts(
        &mut self,
        ticket: &Ticket,
        output: &str,
        parts: &crate::TurnParts,
    ) -> Result<()> {
        if output.trim().is_empty() {
            return Err(Error::Invalid);
        }
        self.store.complete_with_parts(ticket, output, parts)
    }

    /// Only pass final observations from the owner of a bound ticket.
    pub fn settle_turn(
        &mut self,
        ticket: &Ticket,
        evidence: crate::TurnEvidence,
        output: Option<&str>,
    ) -> Result<()> {
        evidence.validate(output)?;
        self.store.settle_turn(ticket, evidence, output)
    }

    /// Evidence is scoped like the original reservation. Absence never proves non-delivery.
    pub fn turn_evidence(
        &self,
        key: &Key,
        profile: &str,
        request: &str,
    ) -> Result<Option<crate::TurnEvidence>> {
        validate(&key.parts())?;
        validate(&[profile, request])?;
        self.store.turn_evidence(key, profile, request)
    }

    /// Release an unsent direct request or return a queued request to its position.
    pub fn cancel_open(&mut self, ticket: &Ticket) -> Result<()> {
        self.store.cancel_open(ticket)
    }

    /// The host must confirm termination and resource cleanup first.
    pub fn confirm_cancel(&mut self, ticket: &Ticket) -> Result<()> {
        self.store.confirm_cancel(ticket)
    }
}

impl<S: ConversationStore> Harness<S> {
    pub fn enqueue(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
    ) -> Result<State> {
        self.enqueue_with_images(key, runtime, request, input, &[])
    }

    pub fn enqueue_with_images(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
        images: &[crate::Image],
    ) -> Result<State> {
        validate_request(key, runtime, request, input, images)?;
        self.store.enqueue(key, runtime, request, input, images)
    }

    pub fn pending(&self, key: &Key) -> Result<Option<Pending>> {
        validate(&key.parts())?;
        self.store.pending(key)
    }

    /// Host must first reconcile delivery and confirm the original execution stopped.
    pub fn abandon(&mut self, ticket: &Ticket) -> Result<()> {
        self.store.abandon(ticket)
    }

    pub fn cancel_queued(&mut self, key: &Key, request: &str) -> Result<()> {
        validate(&key.parts())?;
        validate(&[request])?;
        self.store.cancel_queued(key, request)
    }

    pub fn status(&self, key: &Key, request: &str) -> Result<Option<State>> {
        validate(&key.parts())?;
        validate(&[request])?;
        self.store.status(key, request)
    }

    pub fn unfinished(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
    ) -> Result<Vec<Unfinished>> {
        validate(&[workspace, principal])?;
        self.store.unfinished(workspace, principal, channel)
    }

    /// Get structured history for the requested page. Legacy receipts have no entry.
    pub fn turn_parts(
        &self,
        key: &Key,
        requests: &[&str],
    ) -> Result<std::collections::HashMap<String, crate::TurnParts>> {
        validate(&key.parts())?;
        validate(requests)?;
        if requests.is_empty() {
            return Ok(Default::default());
        }
        self.store.turn_parts(key, requests)
    }

    pub fn history(&self, key: &Key) -> Result<Vec<Turn>> {
        validate(&key.parts())?;
        self.store.history(key)
    }

    /// Read up to `limit` completed turns strictly older than `before` (or from the
    /// newest tail when `before` is `None`), returned in chronological order.
    pub fn history_page(
        &self,
        key: &Key,
        before: Option<i64>,
        limit: usize,
    ) -> Result<crate::HistoryPage> {
        validate(&key.parts())?;
        self.store.history_page(key, before, limit)
    }

    pub fn list(&self, workspace: &str, principal: &str, channel: Channel) -> Result<Vec<String>> {
        validate(&[workspace, principal])?;
        self.store.list(workspace, principal, channel)
    }

    pub fn turn_counts(&self, key: &Key) -> Result<TurnCounts> {
        validate(&key.parts())?;
        self.store.turn_counts(key)
    }
}

impl<S: crate::ports::HistorySearchStore> Harness<S> {
    /// Literal substring lookup scoped to a single owner and channel.
    pub fn search_history(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
        query: &str,
    ) -> Result<Vec<crate::HistoryHit>> {
        validate(&[workspace, principal, query])?;
        self.store
            .search_history(workspace, principal, channel, query)
    }
}

impl<S: crate::ports::SessionSummaryStore> Harness<S> {
    /// Completed sessions, most recently active first. Use unfinished() for
    /// the separate queue and unresolved dispatches.
    pub fn summaries(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
    ) -> Result<Vec<crate::SessionSummary>> {
        validate(&[workspace, principal])?;
        self.store.summaries(workspace, principal, channel)
    }
}

impl<S: crate::ports::TurnCheckpointStore> Harness<S> {
    /// Save a server-issued native turn ID for a bound, unresolved request.
    /// A checkpoint failure cannot authorize resending the prompt.
    pub fn checkpoint_turn(&mut self, ticket: &Ticket, turn_id: &str) -> Result<()> {
        let result =
            validate(&[turn_id]).and_then(|()| self.store.checkpoint_turn(ticket, turn_id));
        if result.is_err() {
            tracing::warn!(target: "turnforge::runtime", "native turn checkpoint unavailable");
        }
        result
    }

    pub fn pending_native_turn(
        &self,
        key: &Key,
        profile: &str,
        request: &str,
    ) -> Result<Option<crate::NativeTurn>> {
        validate(&key.parts())?;
        validate(&[profile, request])?;
        self.store.pending_native_turn(key, profile, request)
    }
}

impl<S: crate::ports::PendingTurnStore> Harness<S> {
    /// Inventory for one runtime only. Queued and resolved requests are excluded.
    pub fn pending_turns(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
        profile: &str,
    ) -> Result<Vec<crate::PendingTurn>> {
        validate(&[workspace, principal, profile])?;
        self.store
            .pending_turns(workspace, principal, channel, profile)
    }
}

#[cfg(feature = "sqlite")]
impl Harness<crate::SqliteStore> {
    #[cfg(feature = "native")]
    pub(crate) fn idle_thread(&self, key: &Key, profile: &str) -> Result<String> {
        self.store.idle_thread(key, profile)
    }

    #[cfg(feature = "native")]
    pub(crate) fn missing_title(&self, key: &Key, profile: &str) -> Result<Option<String>> {
        self.store.missing_title(key, profile)
    }

    /// Store agent metadata separately from user labels and turn receipts.
    /// Set replace only for a live update, never for a stale directory result.
    pub fn cache_title(
        &mut self,
        key: &Key,
        profile: &str,
        thread: &str,
        title: &str,
        replace: bool,
    ) -> Result<bool> {
        self.store.cache_title(key, profile, thread, title, replace)
    }
}
