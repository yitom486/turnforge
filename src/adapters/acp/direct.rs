//! One turn on a fresh connection with host-managed continuity.
use super::{AcpEngineConfig, AcpError, AcpRuntime, AcpUsage, Control, Prompt, Route, runtime};
use crate::{
    Error, Key,
    application::validate_request,
    ports::{Runtime, Session},
    validate,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Trusted host data. The scope helps detect accidental cross-session reuse.
/// Authenticate the owner before looking up this reference.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRef {
    pub key: Key,
    pub profile: String,
    pub engine_runtime: String,
    pub session_id: String,
}

#[derive(Debug, Serialize)]
pub struct AcpReply {
    pub session: SessionRef,
    pub output: String,
    pub usage: Option<AcpUsage>,
}

/// Send once without a TurnForge store. The host serializes turns and handles
/// uncertain results. A request ID correlates events and does not deduplicate.
/// Use a distinct stable profile per account and native storage location.
/// The native session is retained on close. Supply lifecycle settings via
/// `resume` only and leave the config's recovery overrides unset.
///
/// ```no_run
/// use turnforge::{CancellationToken, Key, acp::{AcpEngineConfig, AcpError, Prompt, run_acp}};
/// # fn example(key: &Key, config: &AcpEngineConfig) -> Result<(), AcpError> {
/// let cancel = CancellationToken::default();
/// let first = run_acp(key, "local", "r1", Prompt { text: "Hello", images: &[] },
///                     None, config, (&cancel).into())?;
/// let next = run_acp(key, "local", "r2", Prompt { text: "Continue", images: &[] },
///                    Some(&first.session), config, (&cancel).into())?;
/// # Ok(())
/// # }
/// ```
pub fn run_acp(
    key: &Key,
    profile: &str,
    request: &str,
    input: Prompt<'_>,
    resume: Option<&SessionRef>,
    config: &AcpEngineConfig,
    control: Control<'_>,
) -> Result<AcpReply, AcpError> {
    crate::telemetry::observe("direct", false, || {
        let engine = AcpRuntime {
            key,
            profile: runtime(config, profile)?,
            route: Route {
                config,
                shared: None,
            },
            cancel: control.cancel,
            live: control.interaction.map(Arc::new),
        };
        engine.check_cancelled()?;
        validate_request(key, engine.profile(), request, input.text, input.images)?;
        if config.resume_session_id.is_some()
            || config.restore_policy.is_some()
            || config.suppress_replay_updates.is_some()
        {
            return Err(super::AcpEngineError::Protocol(
                "use the scoped resume argument for session recovery".into(),
            )
            .into());
        }
        if let Some(saved) = resume {
            if saved.key.parts() != key.parts() {
                return Err(Error::ThreadMismatch.into());
            }
            if saved.engine_runtime != config.engine_runtime || saved.profile != profile {
                return Err(Error::RuntimeMismatch.into());
            }
            validate(&[&saved.session_id])?;
        }
        let expected = resume.map(|saved| saved.session_id.as_str());
        let mut session = engine.open(expected)?.with_prompt(request, input.images);
        let result = (|| {
            validate(&[session.id()])?;
            if expected.is_some_and(|id| id != session.id()) {
                return Err(Error::ThreadMismatch.into());
            }
            engine.check_cancelled()?;
            session.send(input.text)
        })();
        let session_id = session.id().to_owned();
        session.close()?;
        let (output, usage) = result?;
        if output.trim().is_empty() {
            return Err(Error::Invalid.into());
        }
        let session = SessionRef {
            key: key.clone(),
            profile: profile.to_owned(),
            engine_runtime: config.engine_runtime.clone(),
            session_id,
        };
        Ok((
            AcpReply {
                session,
                output,
                usage,
            },
            "completed",
        ))
    })
}
