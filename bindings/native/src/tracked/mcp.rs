//! Host-selected MCP services for one freshly opened native route.
use super::{RouteControls, TrackedGroup};
use crate::{
    CancelRegistration, CancellationToken, Key,
    native::{ClientError, mcp::McpServer, stdio::McpMonitor},
    ports::ExecutionStore,
    runtime::{Protocol, SessionId},
};
use std::collections::HashMap;

/// The host supplies trusted descriptors and an independent revocation signal
/// per authorization scope. Neither configuration nor discovery grants access.
#[derive(Default)]
pub struct McpConfig {
    pub servers: Vec<McpServer>,
    /// Exact (server, tool) pairs checked before every prompt, including restores.
    pub required_tools: Vec<(String, String)>,
    /// Cancel to retire this authorization, including any currently active turn.
    pub revocation: CancellationToken,
}

type Resolve = Box<dyn Fn(&Key) -> Result<McpConfig, ClientError>>;

#[derive(Default)]
pub(super) struct Routes {
    resolve: Option<Resolve>,
    pub(super) open: HashMap<SessionId, Scope>,
}

pub(super) struct Scope {
    owner: Key,
    pub(super) probe: bool,
    required: Vec<(String, String)>,
    pub(super) revocation: CancellationToken,
    // ACP monitors of one route share the same upstream revocation signal.
    monitor: Option<CancelRegistration>,
}

impl Routes {
    pub(super) fn check_owner(&self, key: &Key, id: &SessionId) -> Result<(), ClientError> {
        match self.open.get(id) {
            Some(scope) if scope.owner.parts() == key.parts() => check(&scope.revocation),
            None if self.resolve.is_none() => Ok(()),
            _ => Err(ClientError::SessionMismatch),
        }
    }

    pub(super) fn resolve(
        &self,
        key: &Key,
    ) -> Result<(Vec<McpServer>, Option<Scope>), ClientError> {
        let Some(resolve) = &self.resolve else {
            return Ok((vec![], None));
        };
        let McpConfig {
            servers,
            required_tools,
            revocation,
        } = resolve(key)?;
        check(&revocation)?;
        let probe = !servers.is_empty() || !required_tools.is_empty();
        Ok((
            servers,
            Some(Scope {
                owner: key.clone(),
                probe,
                required: required_tools,
                revocation,
                monitor: None,
            }),
        ))
    }
}

pub(super) fn check(token: &CancellationToken) -> Result<(), ClientError> {
    if token.is_cancelled() {
        Err(ClientError::McpUnavailable)
    } else {
        Ok(())
    }
}

impl<S: ExecutionStore + 'static> TrackedGroup<'_, S> {
    /// Select trusted services before creating a route. Re-evaluated on strict
    /// load/resume, never for replay. Keep the host's policy current after revocation.
    pub fn with_mcp(
        mut self,
        resolve: impl Fn(&Key) -> Result<McpConfig, ClientError> + 'static,
    ) -> Result<Self, ClientError> {
        if !self.group.session_ids().is_empty() {
            return Err(ClientError::Configuration);
        }
        self.mcp.resolve = Some(Box::new(resolve));
        Ok(self)
    }
}

impl RouteControls<'_, '_> {
    /// Borrow the verified native ID, including during initial configuration.
    pub fn session_id(&self) -> &SessionId {
        self.id
    }

    fn check_scope(&self) -> Result<(), ClientError> {
        if let Some(scope) = &self.scope {
            check(&scope.revocation)?;
        }
        Ok(())
    }

    fn link_monitor(&mut self, monitor: McpMonitor) {
        if let Some(scope) = self.scope.as_mut()
            && scope.monitor.is_none()
        {
            scope.probe = true;
            scope.monitor = Some(scope.revocation.register(move || monitor.revoke()));
        }
    }

    /// Register the actual ACP transport only. A separate probe cannot prove
    /// that the agent is using the same service, credentials or catalog.
    pub async fn monitor_mcp(&mut self, server: &str) -> Result<McpMonitor, ClientError> {
        self.check_scope()?;
        let monitor = self.group.monitor_mcp(self.id, server).await?;
        self.link_monitor(monitor.clone());
        Ok(monitor)
    }

    /// Additional requirements apply to the current connection only. Put
    /// mandatory requirements in McpConfig so restoration reinstalls them.
    pub async fn require_mcp_tool(&mut self, server: &str, tool: &str) -> Result<(), ClientError> {
        self.check_scope()?;
        self.group.require_mcp_tool(self.id, server, tool).await?;
        if self.scope.as_ref().is_some_and(|s| s.monitor.is_none())
            && self.capabilities()?.protocol == Protocol::Acp
        {
            self.monitor_mcp(server).await?;
        }
        Ok(())
    }

    /// Test registered requirements without sending a prompt. Success with
    /// no requirements is not evidence of discovery.
    pub async fn ensure_mcp(&mut self) -> Result<(), ClientError> {
        self.check_scope()?;
        self.group.ensure_mcp(self.id).await?;
        self.check_scope()
    }

    pub(super) async fn prepare_mcp(&mut self) -> Result<(), ClientError> {
        self.check_scope()?;
        // Keep the remaining requirements if setup is interrupted.
        while let Some((server, tool)) =
            self.scope.as_ref().and_then(|s| s.required.last().cloned())
        {
            self.require_mcp_tool(&server, &tool).await?;
            if let Some(scope) = &mut self.scope {
                scope.required.pop();
            }
        }
        Ok(())
    }
}
