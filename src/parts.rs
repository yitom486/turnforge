//! Display-only parts. Provider IDs, tool inputs, output, patch bodies and interaction
//! payloads never form part of this schema.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnParts {
    pub items: Vec<TurnPart>,
    /// Last recognized native whole-turn snapshot. None means no authoritative list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<TurnDiff>>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnPart {
    Summary {
        text: String,
    },
    Tool {
        kind: ToolKind,
        outcome: ToolOutcome,
        changes: Vec<TurnDiff>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Search,
    Execute,
    Mcp,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Completed,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnDiff {
    pub path: String,
    pub change: ChangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Edit,
    Delete,
    Move { to: String },
}
