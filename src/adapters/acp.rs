//! Optional synchronous adapter. Each non-replayed request owns one engine session.
use crate::{
    Error, Harness, Key, State, Turn,
    ports::{self, ConversationStore, ExecutionStore},
    validate,
};
pub use agentpools::CancellationToken;
use agentpools::{AgentBackend, AgentSession};
pub use agentpools_acp_engine::AcpEngineConfig;
use agentpools_acp_engine::{
    AcpEngineBackend, AcpEngineError, AcpEnginePrompt, AcpEngineResponse, SharedAcpEngineBackend,
};
mod direct;
pub use crate::telemetry::UsageSnapshot as AcpUsage;
pub use direct::{AcpReply, SessionRef, run_acp};
mod live;
#[cfg(feature = "sqlite")]
mod shared;
use crate::Image;
use base64::{Engine, engine::general_purpose::STANDARD};
use live::Gate;
pub use live::{Events, Interaction, interaction};
use std::sync::Arc;

pub struct Prompt<'a> {
    pub text: &'a str,
    pub images: &'a [Image],
}

pub struct Control<'a> {
    pub cancel: &'a CancellationToken,
    pub interaction: Option<Interaction>,
}

impl<'a> From<&'a CancellationToken> for Control<'a> {
    fn from(cancel: &'a CancellationToken) -> Self {
        Self {
            cancel,
            interaction: None,
        }
    }
}

#[cfg(feature = "sqlite")]
pub use shared::SharedAcp;
type Session = Box<dyn AgentSession<AcpEnginePrompt, AcpEngineResponse, AcpEngineError>>;

struct Route<'a> {
    config: &'a AcpEngineConfig,
    shared: Option<&'a SharedAcpEngineBackend>,
}

impl Route<'_> {
    fn open(
        &self,
        resume: Option<String>,
        gate: Option<Arc<Gate>>,
        cancel: &CancellationToken,
    ) -> Result<(String, Session), AcpEngineError> {
        let mut cfg = self.config.clone();
        if let Some(gate) = gate {
            if cfg.permission_handler.is_some() {
                return Err(AcpEngineError::Protocol(
                    "conflicting permission handlers".into(),
                ));
            }
            cfg.auto_approve_permissions = false;
            cfg.permission_handler = Some(gate);
        }
        cfg.ephemeral = false;
        cfg.restore_policy = resume.as_ref().map(|_| "restore-only".into());
        cfg.resume_session_id = resume;
        cfg.suppress_replay_updates = Some(true);
        if let Some(backend) = self.shared {
            let session = backend.open_with_cancellation(&cfg, cancel)?;
            Ok((session.session_id().into(), Box::new(session)))
        } else {
            let session = AcpEngineBackend.open_with_cancellation(&cfg, cancel)?;
            Ok((session.session_id().into(), Box::new(session)))
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("pi-native supports one active session per connection, use isolated requests")]
    SingleSession,
    #[error(transparent)]
    Ledger(#[from] Error),
    #[error(transparent)]
    Engine(#[from] AcpEngineError),
    #[error("cancelled before dispatch or confirmed stopped by the engine")]
    Cancelled,
    #[error("no complete answer, stop reason: {0}")]
    Incomplete(String),
}

fn runtime(config: &AcpEngineConfig, profile: &str) -> Result<String, Error> {
    validate(&[&config.engine_runtime, profile])?;
    let name = format!(
        "acp/{}/{}/{}",
        config.engine_runtime.len(),
        config.engine_runtime,
        profile
    );
    validate(&[&name])?;
    Ok(name)
}

struct AcpRuntime<'a> {
    key: &'a Key,
    route: Route<'a>,
    profile: String,
    live: Option<Arc<Interaction>>,
    cancel: &'a CancellationToken,
}

struct AcpSession {
    id: String,
    session: Session,
    gate: Option<Arc<Gate>>,
    request: String,
    images: Vec<Image>,
    timeout: std::time::Duration,
    cancel: CancellationToken,
}

impl ports::RuntimeError for AcpError {
    fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

fn engine_failure(error: AcpEngineError) -> AcpError {
    match error {
        AcpEngineError::Cancelled => AcpError::Cancelled,
        other => other.into(),
    }
}

impl ports::Runtime for AcpRuntime<'_> {
    type Error = AcpError;
    type Session = AcpSession;

    fn profile(&self) -> &str {
        &self.profile
    }

    fn check_cancelled(&self) -> Result<(), AcpError> {
        if self.cancel.is_cancelled() {
            Err(AcpError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn open_turn(&self, claim: &crate::Claim) -> Result<AcpSession, AcpError> {
        Ok(self
            .open(claim.resume.as_deref())?
            .with_prompt(&claim.request, &claim.images))
    }
    fn open(&self, resume: Option<&str>) -> Result<AcpSession, AcpError> {
        let auto = self.route.config.auto_approve_permissions
            && self.route.config.permission_handler.is_none();
        let gate = (auto || self.live.is_some()).then(|| {
            Arc::new(Gate::new(
                self.live.clone(),
                auto,
                self.cancel.clone(),
                self.key.clone(),
            ))
        });
        let (id, session) = self
            .route
            .open(resume.map(str::to_owned), gate.clone(), self.cancel)
            .map_err(engine_failure)?;
        Ok(AcpSession {
            id,
            session,
            gate,
            request: String::new(),
            images: Vec::new(),
            timeout: self.route.config.prompt_timeout,
            cancel: self.cancel.clone(),
        })
    }
}

impl ports::Session for AcpSession {
    type Error = AcpError;

    fn id(&self) -> &str {
        &self.id
    }

    fn run(&mut self, input: &str) -> Result<String, AcpError> {
        self.send(input).map(|(output, _)| output)
    }

    fn close(mut self) -> Result<(), AcpError> {
        self.session.close()?;
        Ok(())
    }
}

impl AcpSession {
    fn with_prompt(mut self, request: &str, images: &[Image]) -> Self {
        self.request = request.to_owned();
        self.images = images.to_vec();
        self
    }

    fn send(&mut self, input: &str) -> Result<(String, Option<AcpUsage>), AcpError> {
        let mut content = Vec::new();
        if !input.is_empty() {
            content.push(serde_json::json!({"type":"text","text":input}));
        }
        for image in &self.images {
            let kind = if image.info().is_audio() {
                "audio"
            } else {
                "image"
            };
            content.push(serde_json::json!({"type":kind,"mimeType":image.info().mime_type,"data":STANDARD.encode(image.bytes())}));
        }
        let prompt = AcpEnginePrompt::from_content(content);
        let mut execute = |prompt| self.session.run(prompt, &self.cancel);
        let response = match &self.gate {
            Some(gate) => gate.run(&self.id, &self.request, self.timeout, prompt, execute),
            None => execute(prompt),
        }
        .map_err(engine_failure)?;
        let usage = response
            .usage
            .as_ref()
            .and_then(crate::telemetry::acp_usage);
        if response.stop_reason != "end_turn" {
            return Err(AcpError::Incomplete(response.stop_reason));
        }
        Ok((response.text, usage))
    }
}

impl<S: ConversationStore> Harness<S> {
    /// Persist a request without storing credentials or launching a process.
    pub fn enqueue_acp(
        &mut self,
        key: &Key,
        profile: &str,
        request: &str,
        input: &str,
        config: &AcpEngineConfig,
    ) -> Result<State, Error> {
        self.enqueue_acp_prompt(
            key,
            profile,
            request,
            Prompt {
                text: input,
                images: &[],
            },
            config,
        )
    }
    pub fn enqueue_acp_prompt(
        &mut self,
        key: &Key,
        profile: &str,
        request: &str,
        input: Prompt<'_>,
        config: &AcpEngineConfig,
    ) -> Result<State, Error> {
        self.enqueue_with_images(
            key,
            &runtime(config, profile)?,
            request,
            input.text,
            input.images,
        )
    }
}

impl<S: ExecutionStore> Harness<S> {
    /// Execute at most one queued request. No automatic retries or background loops.
    pub fn run_next_acp(
        &mut self,
        key: &Key,
        profile: &str,
        config: &AcpEngineConfig,
        cancel: &CancellationToken,
    ) -> Result<Option<Turn>, AcpError> {
        self.run_next_acp_with(key, profile, config, cancel.into())
    }
    pub fn run_next_acp_with(
        &mut self,
        key: &Key,
        profile: &str,
        config: &AcpEngineConfig,
        control: Control<'_>,
    ) -> Result<Option<Turn>, AcpError> {
        self.run_next_via(
            key,
            profile,
            Route {
                config,
                shared: None,
            },
            control,
        )
    }

    fn run_next_via(
        &mut self,
        key: &Key,
        profile: &str,
        route: Route<'_>,
        control: Control<'_>,
    ) -> Result<Option<Turn>, AcpError> {
        crate::telemetry::observe("run_next", route.shared.is_some(), || {
            let engine = AcpRuntime {
                key,
                profile: runtime(route.config, profile)?,
                route,
                cancel: control.cancel,
                live: control.interaction.map(Arc::new),
            };
            self.run_next_observed(key, &engine)
        })
    }

    /// The host supplies a stable, non-secret profile identifying the agent and account.
    /// On failure inspect pending() before deciding whether a retry is safe.
    pub fn ask_acp(
        &mut self,
        key: &Key,
        profile: &str,
        request: &str,
        input: &str,
        config: &AcpEngineConfig,
        cancel: &CancellationToken,
    ) -> Result<String, AcpError> {
        self.ask_acp_with(
            key,
            profile,
            request,
            Prompt {
                text: input,
                images: &[],
            },
            config,
            cancel.into(),
        )
    }
    pub fn ask_acp_with(
        &mut self,
        key: &Key,
        profile: &str,
        request: &str,
        input: Prompt<'_>,
        config: &AcpEngineConfig,
        control: Control<'_>,
    ) -> Result<String, AcpError> {
        self.ask_via(
            key,
            profile,
            request,
            input,
            Route {
                config,
                shared: None,
            },
            control,
        )
    }

    fn ask_via(
        &mut self,
        key: &Key,
        profile: &str,
        request: &str,
        input: Prompt<'_>,
        route: Route<'_>,
        control: Control<'_>,
    ) -> Result<String, AcpError> {
        crate::telemetry::observe("ask", route.shared.is_some(), || {
            let engine = AcpRuntime {
                key,
                profile: runtime(route.config, profile)?,
                route,
                cancel: control.cancel,
                live: control.interaction.map(Arc::new),
            };
            self.ask_observed(key, request, input.text, input.images, &engine)
        })
    }
}
