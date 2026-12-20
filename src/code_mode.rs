//! Explicit local Code Mode for hosts that opt in to QuickJS.
//!
//! Never selected automatically by ACP. Build a separate instance for each
//! trusted scope. A manifest supplies the catalog, not the authority to invoke
//! a tool. The host's invoker must recheck permission and arguments every time.

use crate::{CancellationToken, telemetry::TraceContext};
use rmcp_router::{
    Exposure, RouterManifest,
    codemode::{
        Catalog, CodeExecutor, CodeModeConfig, CodeModeError, ExecuteError, ExecuteOutput,
        ExecutionConfig, ExecutionErrorKind, QuickJsExecutor, ToolBinding, ToolInvokeError,
        ToolInvoker,
    },
};
use serde_json::{Map, Value};
use std::{sync::Arc, time::Instant};
use tokio::sync::Semaphore;
use tracing::{Instrument, field::Empty};

// QuickJS dispatches tools on a different Tokio task. Bind the subscriber and
// parent per execution, never to the catalog shared by multiple callers.
struct ScopedInvoker {
    inner: Arc<dyn ToolInvoker>,
    trace: TraceContext,
    signal: tokio_util::sync::CancellationToken,
}

impl ToolInvoker for ScopedInvoker {
    fn invoke<'a>(
        &'a self,
        name: &'a str,
        args: Option<Map<String, Value>>,
    ) -> rmcp_router::BoxFuture<'a, Result<Value, ToolInvokeError>> {
        Box::pin(self.trace.clone().bind(async move {
            let span = tracing::info_span!(target: "turnforge::code_mode", "code_mode.tool",
                outcome = Empty, elapsed_ms = Empty);
            let started = Instant::now();
            let result = async {
                // A tool request may already have crossed the JS bridge when
                // this scope is revoked. Do not start a queued host invocation.
                if self.signal.is_cancelled() {
                    return Err(ToolInvokeError {
                        kind: ExecutionErrorKind::Cancelled,
                        message: "cancelled before tool invocation".into(),
                    });
                }
                self.inner.invoke(name, args).await
            }
            .instrument(span.clone())
            .await;
            let outcome = if result.is_ok() { "ok" } else { "error" };
            crate::telemetry::finish(&span, started, outcome);
            result
        }))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Catalog(#[from] CodeModeError),
    #[error("invalid code execution concurrency limit")]
    InvalidLimit,
    #[error("code execution capacity exhausted")]
    Busy,
}

/// An immutable tool catalog and invoker. QuickJS state is fresh per call.
/// Share this instance via Arc to share its concurrency budget.
pub struct LocalCodeMode {
    bindings: Vec<ToolBinding>,
    declarations: String,
    invoker: Arc<dyn ToolInvoker>,
    config: ExecutionConfig,
    slots: Option<Semaphore>,
    revocation: Option<CancellationToken>,
}

impl LocalCodeMode {
    /// Only routes explicitly exposed to Code Mode (including group defaults)
    /// are bound. Tool annotations can further restrict this set.
    pub fn new(
        manifest: &RouterManifest,
        invoker: Arc<dyn ToolInvoker>,
        execution: ExecutionConfig,
    ) -> Result<Self, Error> {
        let limit = execution.max_concurrent_executions;
        if limit > Semaphore::MAX_PERMITS {
            return Err(Error::InvalidLimit);
        }
        let config = CodeModeConfig::builder()
            .default_exposure(Exposure::DIRECT)
            .execution(execution)
            .build();
        let catalog = Catalog::from_manifest(manifest, &config, None);
        if !catalog.validation_errors.is_empty() {
            return Err(CodeModeError::Validation(catalog.validation_errors).into());
        }
        Ok(Self {
            declarations: catalog.render_all_dts(&config),
            bindings: catalog.code_mode_bindings,
            invoker,
            config: config.execution,
            revocation: None,
            slots: (limit != 0).then(|| Semaphore::new(limit)),
        })
    }

    /// Bind the lifetime of this catalog to one host authorization scope.
    /// Revocation interrupts active scripts and prevents new runs. The invoker
    /// and service must still authorize each operation at the point of use.
    pub fn with_revocation(mut self, token: CancellationToken) -> Self {
        self.revocation = Some(token);
        self
    }

    /// TypeScript declarations for the filtered tool set.
    pub fn declarations(&self) -> &str {
        &self.declarations
    }

    /// Reject excess work immediately. Script and tool errors stay in
    /// ExecuteOutput. A timeout or cancellation never triggers a retry.
    pub async fn execute(
        &self,
        code: &str,
        cancel: &CancellationToken,
    ) -> Result<ExecuteOutput, Error> {
        let span = tracing::info_span!(target: "turnforge::code_mode", "code_mode.execute",
            outcome = Empty, elapsed_ms = Empty, tool_calls = Empty);
        let started = Instant::now();
        let result = self.run(code, cancel).instrument(span.clone()).await;
        let (outcome, tool_calls) = match &result {
            Err(Error::Busy) => ("busy", 0),
            Err(_) => ("error", 0),
            Ok(output) => {
                let outcome = match output.error.as_ref().map(|error| &error.kind) {
                    Some(ExecutionErrorKind::Cancelled) => "cancelled",
                    Some(ExecutionErrorKind::Timeout) => "timeout",
                    _ if output.ok => "ok",
                    _ => "error",
                };
                (outcome, output.tool_calls as u64)
            }
        };
        let elapsed_ms = crate::telemetry::finish(&span, started, outcome);
        span.record("tool_calls", tool_calls);
        span.in_scope(
            || tracing::info!(target: "turnforge::code_mode", outcome, elapsed_ms, tool_calls),
        );
        result
    }

    async fn run(&self, code: &str, cancel: &CancellationToken) -> Result<ExecuteOutput, Error> {
        if cancel.is_cancelled()
            || self
                .revocation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            return Ok(ExecuteOutput::failure(ExecuteError::new(
                ExecutionErrorKind::Cancelled,
                "cancelled before execution",
            )));
        }
        let _slot = self
            .slots
            .as_ref()
            .map(Semaphore::try_acquire)
            .transpose()
            .map_err(|_| Error::Busy)?;
        let signal = tokio_util::sync::CancellationToken::new();
        let notify = signal.clone();
        let _link = cancel.register(move || notify.cancel());
        let _revocation = self.revocation.as_ref().map(|token| {
            let notify = signal.clone();
            token.register(move || notify.cancel())
        });
        Ok(QuickJsExecutor::new()
            .execute(
                code,
                &self.bindings,
                Arc::new(ScopedInvoker {
                    inner: self.invoker.clone(),
                    trace: TraceContext::capture(),
                    signal: signal.clone(),
                }),
                &self.config,
                signal,
            )
            .await)
    }
}
