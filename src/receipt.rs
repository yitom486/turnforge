//! Provider-neutral evidence for a single initial prompt. Never infer receipt from a write.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchStage {
    NotSent,
    Attempted,
    Submitted,
    Written,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    NotSent,
    Rejected,
    Completed,
    Failed,
    Cancelled,
    CancelUnconfirmed,
    Unknown,
}

/// Final observations, separate from the local ledger phase. False flags mean
/// no positive evidence. No content, tool arguments, credentials or wire IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEvidence {
    pub delivery: DispatchStage,
    pub accepted: bool,
    pub queued: bool,
    pub running: bool,
    pub outcome: TurnOutcome,
}

impl TurnEvidence {
    /// Engine outcome and duration only. Storage commit is a separate operation.
    pub fn record(self, elapsed: std::time::Duration) {
        tracing::info!(target: "turnforge::runtime", operation = "execution",
            outcome = ?self.outcome, delivery = ?self.delivery,
            accepted = self.accepted, queued = self.queued, running = self.running,
            elapsed_ms = elapsed.as_millis() as u64);
    }

    pub(crate) fn validate(&self, output: Option<&str>) -> Result<()> {
        if let Some(text) = output
            && (self.outcome != TurnOutcome::Completed || text.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
        if self.outcome == TurnOutcome::Rejected && (self.accepted || self.queued || self.running) {
            return Err(Error::Invalid);
        }
        if self.outcome == TurnOutcome::NotSent
            && (self.delivery != DispatchStage::NotSent
                || self.accepted
                || self.queued
                || self.running)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// Host-only lookup key. A provider may reuse the same turn ID across threads.
/// Deliberately omitted from telemetry, serialization and Debug output.
#[derive(PartialEq, Eq)]
pub struct NativeTurn {
    pub thread: String,
    pub turn_id: String,
}

/// A scoped, read-only snapshot. Includes live reservations. Never authorizes
/// retry or resolution and does not expose a ticket, prompt or native ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTurn {
    pub name: String,
    pub request: String,
    /// True if the reservation came from the durable queue.
    pub durable: bool,
    /// True after binding, even without proof the provider received anything.
    pub dispatched: bool,
    pub evidence: Option<TurnEvidence>,
    pub has_checkpoint: bool,
}
