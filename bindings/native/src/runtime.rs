//! The protocol layer owns the catalog. Discovery never launches a candidate.
#[cfg(feature = "runtime-events")]
pub use acp_client::adapters::events::TaskActivity;
pub use acp_client::adapters::events::{ChildSession, SessionEvent, Subscription};
pub use acp_client::adapters::runtime::*;
pub use acp_client::prompt::ContentBlock;

use crate::native::{Agent, ClientError, Error, Scope, stdio};
use std::path::PathBuf;

/// All upstream recipes, even if no candidate was found. Never treats an ID as a command.
pub fn discover() -> impl Iterator<Item = (&'static Runtime, Option<PathBuf>)> {
    BUILTINS.iter().map(|recipe| (recipe, recipe.discover()))
}

impl Agent {
    /// New, account-scoped ACP profiles only. Keep the original ID, program and
    /// arguments via Agent::acp for legacy sessions. Never change protocols implicitly.
    pub fn builtin_acp(
        account: &str,
        id: &str,
        program: PathBuf,
        options: stdio::SessionOptions,
    ) -> Result<Self, Error> {
        let recipe = lookup(id).ok_or(ClientError::ResourceNotFound)?;
        let dialect = recipe.dialect.ok_or(ClientError::MethodNotFound)?;
        // A catalog dialect must not silently adopt a standard ACP profile
        // with the same command and ID.
        Self::acp_route(
            Scope::Account(account),
            &format!("builtin-acp:{}", recipe.id),
            recipe.acp_config(&program)?,
            options,
            crate::AcpRoute(dialect),
        )
    }
}

/// Snapshot for a UI. A busy route may be reserved before its first write.
/// Only the turn's own handle can confirm a steer or request cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Actions {
    pub state: SessionState,
    pub steer: Support,
    pub cancel: Support,
    /// Independent, trackable next-turn submission. List/delete are insufficient.
    pub native_queue: Support,
}

/// No RPC, queue mutation or delivery. Recheck after a transition and reconcile
/// outstanding receipts before starting work, even if the route is ready.
pub fn actions(group: &mut SessionGroup<'_>, id: &SessionId) -> Result<Actions, ClientError> {
    let state = group.session_state(id);
    let mut result = Actions {
        state,
        steer: Support::No,
        cancel: Support::No,
        native_queue: Support::No,
    };
    if state == SessionState::Busy {
        let capabilities = group.capabilities(id)?;
        result.steer = capabilities.get(Feature::Steer).available;
        result.cancel = capabilities.get(Feature::Cancel).available;
        result.native_queue = capabilities.get(Feature::NativeQueue).available;
    }
    Ok(result)
}

impl crate::native::ToolEvent {
    /// Convert a live runtime update to the single-job tool view. Correlate by
    /// group, session, request and tool ID. Ignore titles, raw I/O and patches.
    pub fn from_update(update: &SessionUpdate) -> Option<Self> {
        let event = match update {
            SessionUpdate::ToolCall(t) => stdio::ToolEvent {
                id: t.tool_call_id.to_string(),
                update: false,
                name: t.name.clone(),
                kind: Some(t.kind),
                status: Some(t.status),
            },
            SessionUpdate::ToolCallUpdate(t) => stdio::ToolEvent {
                id: t.tool_call_id.to_string(),
                update: true,
                name: t.fields.name.clone(),
                kind: t.fields.kind,
                status: t.fields.status,
            },
            _ => return None,
        };
        Some(event.into())
    }
}
