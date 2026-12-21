//! Native capabilities, dynamic options and metadata for application controls.
use super::{Agent, ClientError, Error, Launch, codex, stdio};
use std::path::Path;

/// Handshake information. Authentication methods are not a login result.
pub enum Probe {
    Acp(Box<agent_client_protocol::v1::schema::InitializeResponse>),
    Codex(Vec<codex::Model>),
}

pub(super) struct AcpSetup {
    pub dialect: crate::runtime::Dialect,
    pub config: stdio::AcpAgentConfig,
    pub options: stdio::SessionOptions,
    pub settings: Vec<Setting>,
}

impl Agent {
    /// Handshake or model discovery only. Does not allocate a native thread.
    pub async fn probe(&self, cwd: &Path) -> Result<Probe, Error> {
        if !cwd.is_absolute() {
            return Err(ClientError::RelativeDirectory.into());
        }
        match &self.launch {
            Launch::Acp(a) => Ok(Probe::Acp(Box::new(
                stdio::probe(a.config.clone(), a.options.limits).await?,
            ))),
            Launch::Codex(c) => {
                let mut models = codex::list_models(c, cwd).await?;
                models.retain(|m| !m.hidden);
                Ok(Probe::Codex(models))
            }
        }
    }
    /// Apply in order after strict open and before receipt binding. A rejected
    /// option prevents the prompt. Earlier changes may already be effective.
    pub fn with_acp_settings(mut self, settings: Vec<Setting>) -> Result<Self, Error> {
        let Launch::Acp(a) = &mut self.launch else {
            return Err(ClientError::MethodNotFound.into());
        };
        a.settings = settings;
        Ok(self)
    }

    /// Per-job callback. Replaces any earlier tool callback in the native config.
    /// Keep it nonblocking. No command text, outputs, arguments or patch bodies.
    pub fn with_tool_events(mut self, send: impl Fn(ToolEvent) + Send + Sync + 'static) -> Self {
        self.callbacks.tools = Some(std::sync::Arc::new(send));
        self
    }
}

pub enum Setting {
    Mode(String),
    Select(String, String),
    Toggle(String, bool),
}
impl Setting {
    pub(super) fn is_applied(&self, c: &stdio::Conversation) -> bool {
        use stdio::SessionConfigKind as Kind;
        match self {
            Self::Mode(m) => c
                .session_modes()
                .is_some_and(|modes| modes.current_mode_id.0.as_ref() == m),
            Self::Select(k, v) => c
                .config_options()
                .iter()
                .find(|o| o.id.0.as_ref() == k)
                .is_some_and(
                    |o| matches!(&o.kind, Kind::Select(s) if s.current_value.0.as_ref() == v),
                ),
            Self::Toggle(k, v) => c
                .config_options()
                .iter()
                .find(|o| o.id.0.as_ref() == k)
                .is_some_and(|o| matches!(&o.kind, Kind::Boolean(b) if b.current_value == *v)),
        }
    }

    pub(super) async fn apply(self, c: &mut stdio::Conversation) -> Result<(), ClientError> {
        use stdio::SessionConfigOptionValue as Value;
        match self {
            Self::Mode(m) => c.set_mode(&m).await,
            Self::Select(k, v) => c.set_config_option(&k, Value::value_id(v)).await,
            Self::Toggle(k, v) => c.set_config_option(&k, Value::boolean(v)).await,
        }
    }
}

/// The peer's final snapshot, including grouped options. None indicates the
/// peer did not announce a command list. Treat fields as untrusted UI data.
#[derive(Debug)]
pub struct AcpControls {
    pub options: Vec<stdio::SessionConfigOption>,
    pub modes: Option<stdio::SessionModeState>,
    pub commands: Option<Vec<stdio::AvailableCommand>>,
}
impl AcpControls {
    pub(super) fn read(c: &stdio::Conversation) -> Self {
        Self {
            options: c.config_options().to_vec(),
            modes: c.session_modes().cloned(),
            commands: c.available_commands().map(<[_]>::to_vec),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Completed,
    Failed,
    Unconfirmed,
}

/// An incremental update. Merge by id only within this job. Missing fields
/// leave previous metadata unchanged. A file count is not a patch.
#[derive(Clone, Debug)]
pub struct ToolEvent {
    pub id: String,
    pub turn_id: Option<String>,
    pub kind: Option<String>,
    pub server: Option<String>,
    pub name: Option<String>,
    pub state: Option<ToolState>,
    pub files: Option<usize>,
}

impl From<stdio::ToolEvent> for ToolEvent {
    fn from(e: stdio::ToolEvent) -> Self {
        let state = match e.status {
            Some(stdio::ToolCallStatus::Completed) => Some(ToolState::Completed),
            Some(stdio::ToolCallStatus::Failed) => Some(ToolState::Failed),
            Some(_) => Some(ToolState::Running),
            None if !e.update => Some(ToolState::Running),
            None => None,
        };
        Self {
            id: e.id,
            turn_id: None,
            kind: e.kind.map(|k| format!("{k:?}")),
            server: None,
            name: e.name,
            state,
            files: None,
        }
    }
}
impl ToolEvent {
    pub(super) fn codex(e: codex::ToolEvent) -> Option<Self> {
        use codex::ToolActivity as A;
        let mut event = Self {
            id: e.item_id,
            turn_id: Some(e.turn_id),
            kind: None,
            server: None,
            name: None,
            state: None,
            files: None,
        };
        let (info, state) = match e.activity {
            A::Started(i) => (i, ToolState::Running),
            A::Completed(i) => {
                let status = match i.status.as_deref() {
                    Some("completed" | "success" | "succeeded") => ToolState::Completed,
                    Some("failed" | "declined" | "cancelled" | "canceled" | "interrupted") => {
                        ToolState::Failed
                    }
                    _ => ToolState::Unconfirmed,
                };
                (i, status)
            }
            A::PatchUpdated(n) => {
                event.files = Some(n);
                return Some(event);
            }
            _ => return None,
        };
        event.state = Some(state);
        event.kind = Some(info.kind);
        event.server = info.server;
        event.name = info.tool;
        Some(event)
    }
}
