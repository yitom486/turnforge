use crate::{
    Channel, Claim, Key, Pending, Result, Start, State, Ticket, Turn, TurnCounts, Unfinished,
    memory::{Author, Memory, MemoryQuery},
};
/// All operations are atomic. Only one opening or sent turn may exist per conversation.
/// Reserve before opening, bind the exact thread before dispatch, and never expire sent turns.
/// Reclaiming an opening turn must invalidate its old ticket. No transaction spans a model call.
pub trait ExecutionStore {
    fn begin(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
        images: &[crate::Image],
    ) -> Result<Start>;
    /// Direct-only hosts have no queued work. Stores supporting a queue must
    /// override this and claim a request atomically for the specified scope.
    fn claim_next(&mut self, _key: &Key, _runtime: &str) -> Result<Option<Claim>> {
        Ok(None)
    }
    /// Claim only the authorized FIFO head. Existing stores can release a
    /// mismatched reservation. Prefer checking inside the claim transaction.
    fn claim_expected(&mut self, key: &Key, runtime: &str, request: &str) -> Result<Option<Claim>> {
        let claim = self.claim_next(key, runtime)?;
        if let Some(head) = &claim
            && head.request != request
        {
            self.cancel_open(&head.ticket)?;
            return Ok(None);
        }
        Ok(claim)
    }
    fn bind(&mut self, ticket: &Ticket, thread: &str) -> Result<()>;
    fn complete(&mut self, ticket: &Ticket, output: &str) -> Result<()>;
    /// Adapters without timeline storage retain the text-only completion contract.
    fn complete_with_parts(
        &mut self,
        ticket: &Ticket,
        output: &str,
        _parts: &crate::TurnParts,
    ) -> Result<()> {
        self.complete(ticket, output)
    }
    fn cancel_open(&mut self, ticket: &Ticket) -> Result<()>;
    fn confirm_cancel(&mut self, ticket: &Ticket) -> Result<()>;

    /// Atomically settle a bound turn and its final evidence. Existing hosts
    /// retain the original conservative behavior until they opt in to storage.
    fn settle_turn(
        &mut self,
        ticket: &Ticket,
        evidence: crate::TurnEvidence,
        output: Option<&str>,
    ) -> Result<()> {
        evidence.validate(output)?;
        match (evidence.outcome, output) {
            (crate::TurnOutcome::Completed, Some(text)) => self.complete(ticket, text),
            (crate::TurnOutcome::Cancelled, _) => self.confirm_cancel(ticket),
            _ => Ok(()),
        }
    }

    /// No observation is available for older receipts or stores without this extension.
    fn turn_evidence(
        &self,
        _key: &Key,
        _profile: &str,
        _request: &str,
    ) -> Result<Option<crate::TurnEvidence>> {
        Ok(None)
    }
}

/// Optional read model for listing sessions without decoding turn bodies.
pub trait SessionSummaryStore {
    fn summaries(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
    ) -> Result<Vec<crate::SessionSummary>>;
}

/// Queue and history share the execution ledger. Requests are unique per key, including
/// terminal receipts. A direct call must never skip an earlier queued request.
pub trait ConversationStore {
    fn enqueue(
        &mut self,
        key: &Key,
        runtime: &str,
        request: &str,
        input: &str,
        images: &[crate::Image],
    ) -> Result<State>;
    fn pending(&self, key: &Key) -> Result<Option<Pending>>;
    fn abandon(&mut self, ticket: &Ticket) -> Result<()>;
    fn cancel_queued(&mut self, key: &Key, request: &str) -> Result<()>;
    fn status(&self, key: &Key, request: &str) -> Result<Option<State>>;
    fn unfinished(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
    ) -> Result<Vec<Unfinished>>;
    fn history(&self, key: &Key) -> Result<Vec<Turn>>;
    /// Load display metadata only for explicitly requested, completed receipts.
    fn turn_parts(
        &self,
        _key: &Key,
        _requests: &[&str],
    ) -> Result<std::collections::HashMap<String, crate::TurnParts>> {
        Ok(Default::default())
    }
    /// Read up to `limit` completed turns strictly older than `before` (or from the
    /// newest tail when `before` is `None`), returned in ascending chronological order.
    fn history_page(
        &self,
        key: &Key,
        before: Option<i64>,
        limit: usize,
    ) -> Result<crate::HistoryPage> {
        let all = self.history(key)?;
        let total = all.len();
        if limit == 0 || total == 0 {
            return Ok(crate::HistoryPage {
                turns: Vec::new(),
                total,
                next_before: None,
                has_more: false,
            });
        }
        let end = before
            .map(|cursor| {
                usize::try_from(cursor.saturating_sub(1))
                    .unwrap_or(0)
                    .min(total)
            })
            .unwrap_or(total);
        let start = end.saturating_sub(limit);
        let turns = all.into_iter().skip(start).take(end - start).collect();
        Ok(crate::HistoryPage {
            turns,
            total,
            next_before: (start > 0).then_some((start + 1) as i64),
            has_more: start > 0,
        })
    }
    fn list(&self, workspace: &str, principal: &str, channel: Channel) -> Result<Vec<String>>;
    fn turn_counts(&self, key: &Key) -> Result<TurnCounts>;
}

/// Optional full-text lookup. Never include queued, unconfirmed or abandoned requests.
pub trait HistorySearchStore {
    fn search_history(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
        query: &str,
    ) -> Result<Vec<crate::HistoryHit>>;
}

/// Reads must check tool permissions and source visibility in a single consistent snapshot.
/// Only completed source turns can back notes. Deny cross-owner or transitive access.
pub trait MemoryStore {
    fn set_tool_access(&mut self, key: &Key, server: &str, tool: &str, allow: bool) -> Result<()>;
    fn tool_allowed(&self, key: &Key, server: &str, tool: &str) -> Result<bool>;
    fn set_memory_access(&mut self, reader: &Key, source: &Key, allow: bool) -> Result<()>;
    /// Agent mutations require a live tool grant in the same transaction as the write.
    fn remember(
        &mut self,
        source: &Key,
        request: &str,
        text: &str,
        author: Author,
    ) -> Result<String>;
    fn revise(
        &mut self,
        source: &Key,
        request: &str,
        id: &str,
        revision: u32,
        text: &str,
        author: Author,
    ) -> Result<Option<u32>>;
    /// Only the trusted host may omit a revision. An agent is bound to a completed turn.
    fn forget(
        &mut self,
        source: &Key,
        id: &str,
        revision: Option<u32>,
        agent_request: Option<&str>,
    ) -> Result<bool>;
    fn read_notes(&self, reader: &Key, query: MemoryQuery<'_>) -> Result<Vec<Memory>>;
}

/// Optional trusted storage for a provider's turn ID. The ticket must already
/// be bound. Never replace a different ID or expose an ID after resolution.
pub trait TurnCheckpointStore: ExecutionStore {
    fn checkpoint_turn(&mut self, ticket: &Ticket, turn_id: &str) -> Result<()>;
    /// Select the pending request, runtime and bound thread in one snapshot.
    fn pending_native_turn(
        &self,
        key: &Key,
        profile: &str,
        request: &str,
    ) -> Result<Option<crate::NativeTurn>>;
}

/// Optional read side for recovery. Return opening and sent reservations
/// in submission order with their evidence from the same consistent read.
pub trait PendingTurnStore: ExecutionStore {
    fn pending_turns(
        &self,
        workspace: &str,
        principal: &str,
        channel: Channel,
        profile: &str,
    ) -> Result<Vec<crate::PendingTurn>>;
}
