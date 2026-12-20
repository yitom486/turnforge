//! Optional, scoped tool effects for a host-owned agent-effects runtime.
//!
//! Use this for an individual external operation. Do not wrap a whole ACP turn,
//! replay an arbitrary script, or mirror an existing workflow ledger here.
//! Host code owns authorization, the store, recovery and reconciliation.

use crate::{Key, Result, telemetry::TraceContext, validate};
use agent_effects::{
    EffectBuilder, EffectContext, EffectFailure, EffectKind, EffectStore, Runtime,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{pin::Pin, sync::Arc, time::Instant};
use tracing::{Instrument, field::Empty};

type ActionFuture<T> = Pin<Box<dyn Future<Output = std::result::Result<T, EffectFailure>> + Send>>;

/// Wrap an agent-effects action at the call site, e.g. `builder.run(traced_action(action))`.
/// Only an actual invocation creates an action span. A cached receipt creates none.
/// This propagates tracing only. The effect runtime still owns attempts and recovery.
pub fn traced_action<T, F, Fut>(action: F) -> impl Fn(EffectContext) -> ActionFuture<T>
where
    T: Send + 'static,
    F: Fn(EffectContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = std::result::Result<T, EffectFailure>> + Send + 'static,
{
    let trace = TraceContext::capture();
    let action = Arc::new(action);
    move |ctx| {
        let action = action.clone();
        Box::pin(trace.clone().bind(async move {
            let span = tracing::info_span!(target: "turnforge::durable", "durable.action",
                outcome = Empty, elapsed_ms = Empty);
            let started = Instant::now();
            let result = async move { action(ctx).await }
                .instrument(span.clone())
                .await;
            // A callback result alone cannot establish whether the receipt was committed.
            let outcome = if result.is_ok() { "ok" } else { "error" };
            crate::telemetry::finish(&span, started, outcome);
            result
        }))
    }
}

/// Stable identity for one engine/account profile and logical session.
/// Construct it from trusted host data, never from the tool's arguments.
#[derive(Clone)]
pub struct EffectScope(Sha256);

impl EffectScope {
    pub fn new(key: &Key, profile: &str) -> Result<Self> {
        validate(&key.parts())?;
        validate(&[profile])?;
        let mut hash = Sha256::new();
        hash.update(b"turnforge/effect/v1");
        for part in key.parts().into_iter().chain([profile]) {
            // Lengths keep distinct scopes apart even when IDs contain separators.
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        Ok(Self(hash))
    }

    fn logical_key(&self, call_id: &str) -> Result<String> {
        validate(&[call_id])?;
        let mut hash = self.0.clone();
        hash.update(call_id.as_bytes());
        Ok(format!("tf1-{:x}", hash.finalize()))
    }

    /// Prepare an irreversible write. The upstream runtime also keys by tool
    /// name and checks input mismatches. Use one stable call ID per logical
    /// write, including on retries. Inputs and results may be stored verbatim.
    /// Only enable remote idempotency if the receiver enforces the supplied key.
    pub fn write<S: EffectStore, I: Serialize + ?Sized>(
        &self,
        runtime: &Runtime<S>,
        tool: &str,
        call_id: &str,
        input: &I,
    ) -> Result<EffectBuilder<S>> {
        validate(&[tool])?;
        Ok(runtime
            .effect(tool, self.logical_key(call_id)?)
            .kind(EffectKind::IrreversibleWrite)
            .input(input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Channel;

    #[test]
    fn effect_identity_is_stable_and_delimiter_safe() {
        let key = |w, p| Key::new(w, p, Channel::Topic, "session");
        let scope = EffectScope::new(&key("a/b", "c"), "engine").unwrap();
        let id = scope.logical_key("request").unwrap();
        assert_ne!(id, scope.logical_key("other").unwrap());
        assert_eq!(
            id,
            EffectScope::new(&key("a/b", "c"), "engine")
                .unwrap()
                .logical_key("request")
                .unwrap()
        );
        assert_ne!(
            id,
            EffectScope::new(&key("a", "b/c"), "engine")
                .unwrap()
                .logical_key("request")
                .unwrap()
        );
        assert!(scope.logical_key("").is_err());
        assert!(EffectScope::new(&key("a", "b"), " ").is_err());
    }
}
