//! Conversation identity, receipts and task states. No database or transport dependencies.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Main,
    Topic,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Topic => "topic",
        }
    }
}

/// Application-assigned logical identity, never inferred from the message text.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub(crate) workspace: String,
    pub(crate) principal: String,
    pub(crate) channel: Channel,
    pub(crate) name: String,
}

impl Key {
    pub fn new(workspace: &str, principal: &str, channel: Channel, name: &str) -> Self {
        Self {
            workspace: workspace.into(),
            principal: principal.into(),
            channel,
            name: name.into(),
        }
    }

    /// Stable components in workspace, principal, channel, name order.
    pub fn parts(&self) -> [&str; 4] {
        [
            &self.workspace,
            &self.principal,
            self.channel.name(),
            &self.name,
        ]
    }
}

/// Unpredictable host-only capability. Do not expose tickets to a remote caller or a model.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ticket(pub(crate) String);

impl Ticket {
    /// For trusted stores. Tokens must be unique, unpredictable and renewed per claim.
    pub fn from_token(token: String) -> Self {
        Self(token)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(REDACTED)")
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Start {
    Ready {
        ticket: Ticket,
        resume: Option<String>,
    },
    Replay {
        output: String,
    },
}

#[derive(Debug, Serialize)]
pub struct Pending {
    pub request: String,
    pub ticket: Ticket,
    /// True once the caller has been cleared to send. Delivery may be unknown.
    pub dispatched: bool,
}

#[derive(Debug, Serialize)]
pub struct Turn {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::ImageRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<crate::ImageRef>,
    pub request: String,
    pub input: String,
    pub output: String,
}

/// First completed turn matching a literal query in a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryHit {
    pub name: String,
    /// One-based ordinal among completed turns, including those outside the loaded page.
    pub ordinal: usize,
    pub input: String,
    pub output: String,
}

/// Chronologically ordered slice of completed turns returned by [`crate::Harness::history_page`].
#[derive(Debug, Default, Serialize)]
pub struct HistoryPage {
    pub turns: Vec<Turn>,
    pub total: usize,
    pub next_before: Option<i64>,
    pub has_more: bool,
}

pub(crate) fn validate(ids: &[&str]) -> Result<()> {
    if ids
        .iter()
        .any(|s| s.is_empty() || s.trim() != *s || s.len() > 512 || s.contains('\0'))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum State {
    Queued,
    Opening,
    /// Dispatch authorized. Delivery can still be uncertain.
    Sent,
    Done {
        output: String,
    },
    Abandoned,
    Cancelled,
}

#[derive(Debug, Serialize)]
pub struct Claim {
    #[serde(skip)]
    pub images: Vec<crate::Image>,
    pub ticket: Ticket,
    pub resume: Option<String>,
    pub request: String,
    pub input: String,
}

/// A recovery inventory, intentionally excluding inputs and tickets.
#[derive(Debug, Serialize)]
pub struct Unfinished {
    pub name: String,
    pub runtime: String,
    pub request: String,
    pub state: State,
    pub durable: bool,
}

/// Completed turns only. The preview uses the cached agent title when
/// available, falling back to the first completed input (up to 96 scalars).
#[derive(Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub name: String,
    pub title: String,
    pub turn_count: i64,
    pub last_sequence: i64,
}

/// Current ledger inventory. Retries and replays do not inflate the figures.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct TurnCounts {
    pub queued: i64,
    pub opening: i64,
    pub sent: i64,
    pub done: i64,
    pub abandoned: i64,
    pub cancelled: i64,
}

impl State {
    /// A direct call can only replay a completed request.
    pub fn replay(self) -> Result<Start> {
        match self {
            State::Done { output } => Ok(Start::Replay { output }),
            State::Abandoned => Err(Error::Abandoned),
            State::Cancelled => Err(Error::Cancelled),
            _ => Err(Error::Pending),
        }
    }
}
