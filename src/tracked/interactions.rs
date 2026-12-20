//! Each factory invocation belongs to a single native connection generation.
use super::{Streams, TrackedGroup};
use crate::{
    native::{
        ClientError, Decision, Interaction, codex,
        interaction::{self, Sink},
        stdio,
    },
    ports::ExecutionStore,
    runtime::{NativeTools, SessionId},
};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;

/// Private, one-shot input for the trusted owner of this group.
pub struct InteractionRequest {
    pub session_id: SessionId,
    pub request: String,
    pub card: Interaction,
}

type Slot = Arc<OnceLock<SessionId>>;
type Handler = Arc<dyn Fn(InteractionRequest) + Send + Sync>;

// ACP form payloads carry no session ID. Give each new route a write-once
// identity and fill it only after the protocol confirms the open or restore.
#[derive(Default, Clone)]
pub(super) struct Binding(Arc<Mutex<Option<Slot>>>);

impl Binding {
    pub(super) fn opened(&self, id: &SessionId) {
        if let Some(slot) = self.0.lock().unwrap().take() {
            let _ = slot.set(id.clone());
        }
    }

    fn factory(&self, streams: Streams, send: Handler) -> impl Fn() -> Sink + use<> {
        let binding = self.clone();
        move || {
            let slot = Arc::new(OnceLock::new());
            *binding.0.lock().unwrap() = Some(slot.clone());
            let streams = streams.clone();
            let send = send.clone();
            Arc::new(move |card| {
                let session_id = slot.get()?;
                let streams = streams.lock().unwrap();
                let live = streams.get(session_id)?;
                let request = live.request.clone();
                #[cfg(feature = "chord")]
                let progress = live.progress.clone();
                drop(streams);
                #[cfg(feature = "chord")]
                let waiting = Some(progress.waiting(&card));
                #[cfg(not(feature = "chord"))]
                let waiting = None;
                send(InteractionRequest {
                    session_id: session_id.clone(),
                    request,
                    card,
                });
                waiting
            })
        }
    }
}

impl<S: ExecutionStore + 'static> TrackedGroup<'_, S> {
    /// Install before opening the first route. Replaces the ACP services factory,
    /// reviewer and form handler. Keeps the supplied permission rules.
    pub fn with_acp_interactions(
        mut self,
        mut configure: impl FnMut() -> (stdio::SessionOptions, stdio::ClientServices)
        + Send
        + Sync
        + 'static,
        send: impl Fn(InteractionRequest) + Send + Sync + 'static,
    ) -> Result<Self, ClientError> {
        let sink = self.binding.factory(self.streams.clone(), Arc::new(send));
        self.group = self.group.with_acp_services(move || {
            let (options, services) = configure();
            (interaction::acp(options, sink()), services)
        })?;
        Ok(self)
    }

    /// Replaces the config factory, command/file reviewer, questions and forms.
    /// Sandbox and approval policy remain those supplied by the host.
    pub fn with_codex_interactions(
        mut self,
        mut configure: impl FnMut() -> codex::Config + Send + Sync + 'static,
        send: impl Fn(InteractionRequest) + Send + Sync + 'static,
    ) -> Result<Self, ClientError> {
        let sink = self.binding.factory(self.streams.clone(), Arc::new(send));
        self.group = self.group.with_codex_config(move || {
            let target = sink();
            let review = target.clone();
            let config =
                configure().with_reviewer(move |r| approve(review.clone(), r.method, r.params));
            interaction::codex_inputs(config, target)
        })?;
        Ok(self)
    }

    /// Replace the native tools factory and Claude reviewer. The CLI still
    /// controls when to ask. Do not install this on Pi.
    pub fn with_claude_interactions(
        mut self,
        mut configure: impl FnMut() -> NativeTools + Send + Sync + 'static,
        send: impl Fn(InteractionRequest) + Send + Sync + 'static,
    ) -> Result<Self, ClientError> {
        let sink = self.binding.factory(self.streams.clone(), Arc::new(send));
        self.group = self.group.with_native_tools(move || {
            let target = sink();
            configure().with_claude_reviewer(move |r| approve(target.clone(), r.tool, r.input))
        })?;
        Ok(self)
    }
}

async fn approve(sink: Sink, title: String, params: serde_json::Value) -> bool {
    let details = serde_json::to_string_pretty(&params)
        .ok()
        .filter(|s| s.len() <= 16 * 1024);
    let can_allow = details.is_some();
    let (reply, rx) = oneshot::channel();
    let _waiting = sink(Interaction::Approval {
        title,
        details,
        can_allow,
        can_reject: true,
        reply,
    });
    matches!(rx.await, Ok(Decision::AllowOnce)) && can_allow
}
