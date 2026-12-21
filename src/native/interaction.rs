//! One-shot, per-job replies. Never send these requests to an observation channel.
use super::{Agent, PermissionOptionKind, ToolEvent, codex, stdio};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    AllowOnce,
    RejectOnce,
    Cancel,
}

/// Move each request to exactly one trusted handler. A closed reply sender means
/// the request was withdrawn. Dropping a sender dismisses that request.
pub enum Interaction {
    Approval {
        title: String,
        /// None when the full details cannot be shown safely within 16 KiB.
        details: Option<String>,
        can_allow: bool,
        can_reject: bool,
        reply: oneshot::Sender<Decision>,
    },
    AcpForm(
        Box<stdio::CreateElicitationRequest>,
        oneshot::Sender<stdio::FormAnswer>,
    ),
    Questions(codex::UserInput, oneshot::Sender<codex::Answers>),
    McpForm(Box<codex::McpForm>, oneshot::Sender<codex::FormAnswer>),
    OpenAiForm(Box<codex::McpForm>, oneshot::Sender<codex::FormAnswer>),
}
#[cfg(feature = "chord")]
use super::progress::Waiting;
#[cfg(not(feature = "chord"))]
pub(crate) struct Waiting;
pub(crate) type Sink = Arc<dyn Fn(Interaction) -> Option<Waiting> + Send + Sync>;
pub(super) type ToolSink = Arc<dyn Fn(ToolEvent) + Send + Sync>;

#[derive(Default)]
pub(super) struct Callbacks {
    pub capture: Option<super::history::Capture>,
    pub tools: Option<ToolSink>,
    pub interactions: Option<Sink>,
    pub review_codex: bool,
}

/// Routes tool events and interactive approvals/forms on a persistent pooled connection to the
/// currently active turn only. Dropping [`RouterGuard`] immediately detaches the turn so idle or
/// late server requests can never leak across turns.
#[derive(Default)]
pub(super) struct TurnRouter {
    slot: Mutex<Option<Callbacks>>,
}

pub(super) struct RouterGuard(Arc<TurnRouter>);

impl Drop for RouterGuard {
    fn drop(&mut self) {
        *self.0.slot.lock().unwrap() = None;
    }
}

impl TurnRouter {
    pub(super) fn bind(self: &Arc<Self>, callbacks: Callbacks) -> RouterGuard {
        *self.slot.lock().unwrap() = Some(callbacks);
        RouterGuard(self.clone())
    }

    pub(super) fn capture(&self) -> Option<super::history::Capture> {
        self.slot
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.capture.clone())
    }

    fn current_sink(&self) -> Option<Sink> {
        self.slot
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.interactions.clone())
    }

    fn current_review_sink(&self) -> Option<Sink> {
        self.slot
            .lock()
            .unwrap()
            .as_ref()
            .filter(|c| c.review_codex)
            .and_then(|c| c.interactions.clone())
    }

    pub(super) fn emit_acp_tool(&self, event: stdio::ToolEvent) {
        let sink = self
            .slot
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.tools.clone());
        if let Some(sink) = sink {
            sink(event.into());
        }
    }

    pub(super) fn emit_codex_tool(&self, event: codex::ToolEvent) {
        let sink = self
            .slot
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.tools.clone());
        if let Some(sink) = sink
            && let Some(event) = ToolEvent::codex(event)
        {
            sink(event);
        }
    }

    pub(super) fn install_acp(
        self: &Arc<Self>,
        mut options: stdio::SessionOptions,
        has_interactions: bool,
    ) -> stdio::SessionOptions {
        if !has_interactions {
            return options;
        }
        let reviewer = self.clone();
        options.permissions = options.permissions.with_reviewer(move |r| {
            let sink = reviewer.current_sink();
            async move {
                match sink {
                    Some(sink) => review(sink, r).await,
                    None => None,
                }
            }
        });
        let forms = self.clone();
        options.forms = Some(stdio::FormHandler::new(move |req| {
            let sink = forms.current_sink();
            async move {
                let Some(sink) = sink else {
                    return stdio::FormAnswer::Cancel;
                };
                let (tx, rx) = oneshot::channel();
                let _waiting = sink(Interaction::AcpForm(Box::new(req), tx));
                rx.await.unwrap_or(stdio::FormAnswer::Cancel)
            }
        }));
        options
    }

    pub(super) fn install_codex(
        self: &Arc<Self>,
        mut config: codex::Config,
        has_interactions: bool,
        review_codex: bool,
    ) -> codex::Config {
        if self.capture().is_some() {
            let router = self.clone();
            config = config.with_turn_details(move |e| {
                if let Some(s) = router.capture() {
                    s.codex(e)
                }
            });
        }
        let tools = self.clone();
        config = config.with_tool_events(move |e| tools.emit_codex_tool(e));
        if !has_interactions {
            return config;
        }
        let questions = self.clone();
        let mcp = self.clone();
        let openai = self.clone();
        config = config
            .with_user_input(move |req| {
                let sink = questions.current_sink();
                async move {
                    let Some(sink) = sink else {
                        return codex::Answers::default();
                    };
                    let (tx, rx) = oneshot::channel();
                    let _waiting = sink(Interaction::Questions(req, tx));
                    rx.await.unwrap_or_default()
                }
            })
            .with_mcp_form(move |req| {
                let sink = mcp.current_sink();
                async move {
                    match sink {
                        Some(sink) => form(sink, req, Interaction::McpForm).await,
                        None => codex::FormAnswer::Cancel,
                    }
                }
            })
            .with_openai_form(move |req| {
                let sink = openai.current_sink();
                async move {
                    match sink {
                        Some(sink) => form(sink, req, Interaction::OpenAiForm).await,
                        None => codex::FormAnswer::Cancel,
                    }
                }
            });
        if review_codex {
            let reviewer = self.clone();
            config = config.with_reviewer(move |r| {
                let sink = reviewer.current_review_sink();
                async move {
                    match sink {
                        Some(sink) => codex_review(sink, r).await,
                        None => false,
                    }
                }
            });
        }
        config
    }
}

impl Agent {
    /// Explicitly replaces ACP review/form callbacks and Codex question/form
    /// callbacks. Keep the sink nonblocking. Existing automatic permission rules
    /// and the Codex sandbox and approval policy are unchanged.
    pub fn with_interactions(self, send: impl Fn(Interaction) + Send + Sync + 'static) -> Self {
        self.route_interactions(send, false)
    }

    /// Like with_interactions, also replacing the Codex command/file reviewer.
    /// This never changes the configured approval policy or sandbox. Only an
    /// explicit one-shot decision for a fully displayed request can be accepted.
    pub fn with_reviewed_interactions(
        self,
        send: impl Fn(Interaction) + Send + Sync + 'static,
    ) -> Self {
        self.route_interactions(send, true)
    }

    fn route_interactions(
        mut self,
        send: impl Fn(Interaction) + Send + Sync + 'static,
        review_codex: bool,
    ) -> Self {
        #[cfg(feature = "chord")]
        let progress = self.progress.clone();
        let sink: Sink = Arc::new(move |card| {
            #[cfg(feature = "chord")]
            let guard = progress.waiting(&card);
            #[cfg(not(feature = "chord"))]
            let guard = Waiting;
            send(card);
            Some(guard)
        });
        self.callbacks.interactions = Some(sink);
        self.callbacks.review_codex = review_codex;
        self
    }
}

pub(super) fn apply_direct_acp(
    options: stdio::SessionOptions,
    callbacks: &Callbacks,
) -> stdio::SessionOptions {
    match &callbacks.interactions {
        Some(sink) => acp(options, sink.clone()),
        None => options,
    }
}

pub(super) fn apply_direct_codex(config: codex::Config, callbacks: Callbacks) -> codex::Config {
    let config = match callbacks.capture {
        Some(capture) => config.with_turn_details(move |e| capture.codex(e)),
        None => config,
    };
    let config = match callbacks.tools {
        Some(send) => config.with_tool_events(move |e| {
            if let Some(event) = ToolEvent::codex(e) {
                send(event);
            }
        }),
        None => config,
    };
    let Some(sink) = callbacks.interactions else {
        return config;
    };
    let config = codex_inputs(config, sink.clone());
    if callbacks.review_codex {
        config.with_reviewer(move |r| codex_review(sink.clone(), r))
    } else {
        config
    }
}

pub(crate) fn acp(mut options: stdio::SessionOptions, sink: Sink) -> stdio::SessionOptions {
    let target = sink.clone();
    options.permissions = options
        .permissions
        .with_reviewer(move |r| review(target.clone(), r));
    options.forms = Some(stdio::FormHandler::new(move |req| {
        let sink = sink.clone();
        async move {
            let (tx, rx) = oneshot::channel();
            let _waiting = sink(Interaction::AcpForm(Box::new(req), tx));
            rx.await.unwrap_or(stdio::FormAnswer::Cancel)
        }
    }));
    options
}

pub(crate) fn codex_inputs(config: codex::Config, sink: Sink) -> codex::Config {
    let questions = sink.clone();
    let mcp = sink.clone();
    config
        .with_user_input(move |req| {
            let sink = questions.clone();
            async move {
                let (tx, rx) = oneshot::channel();
                let _waiting = sink(Interaction::Questions(req, tx));
                rx.await.unwrap_or_default()
            }
        })
        .with_mcp_form(move |req| form(mcp.clone(), req, Interaction::McpForm))
        .with_openai_form(move |req| form(sink.clone(), req, Interaction::OpenAiForm))
}

async fn form(
    sink: Sink,
    req: codex::McpForm,
    make: fn(Box<codex::McpForm>, oneshot::Sender<codex::FormAnswer>) -> Interaction,
) -> codex::FormAnswer {
    let (tx, rx) = oneshot::channel();
    let _waiting = sink(make(Box::new(req), tx));
    rx.await.unwrap_or(codex::FormAnswer::Cancel)
}

async fn codex_review(sink: Sink, r: codex::Approval) -> bool {
    let title = match r.method.as_str() {
        "item/commandExecution/requestApproval" => "commandExecution",
        "item/fileChange/requestApproval" => "fileChange",
        _ => return false,
    };
    let details = serde_json::to_string_pretty(&r.params)
        .ok()
        .filter(|s| s.len() <= 16 * 1024);
    let decisions = &r.params["availableDecisions"];
    let can_allow = details.is_some()
        && (decisions.is_null()
            || decisions
                .as_array()
                .is_some_and(|a| a.iter().any(|d| d == "accept")));
    let (tx, rx) = oneshot::channel();
    let _waiting = sink(Interaction::Approval {
        title: title.into(),
        details,
        can_allow,
        can_reject: true,
        reply: tx,
    });
    matches!(rx.await, Ok(Decision::AllowOnce)) && can_allow
}

#[cfg(test)]
#[tokio::test]
async fn codex_review_limits_even_an_overeager_handler_to_available_one_shot_actions() {
    let sink: Sink = Arc::new(|card| {
        let Interaction::Approval { reply, .. } = card else {
            panic!()
        };
        let _ = reply.send(Decision::AllowOnce);
        None
    });
    for (params, allowed) in [
        (
            serde_json::json!({"availableDecisions":["accept","decline"]}),
            true,
        ),
        (
            serde_json::json!({"availableDecisions":["acceptForSession","decline"]}),
            false,
        ),
        (serde_json::json!({"availableDecisions":[]}), false),
        (serde_json::json!({"reason":"a".repeat(16 * 1024)}), false),
    ] {
        let r = codex::Approval {
            method: "item/fileChange/requestApproval".into(),
            params,
        };
        assert_eq!(codex_review(sink.clone(), r).await, allowed);
    }
}

async fn review(sink: Sink, r: stdio::Review) -> Option<String> {
    let pick = |kind| {
        let mut entries = r.request.options.iter().filter(|o| o.kind == kind);
        let first = entries.next()?;
        entries
            .next()
            .is_none()
            .then(|| first.option_id.to_string())
    };
    let fields = &r.request.tool_call.fields;
    let title = fields
        .title
        .as_deref()
        .or(fields.name.as_deref())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect();
    let details = serde_json::to_string_pretty(&r.params)
        .ok()
        .filter(|s| s.len() <= 16 * 1024);
    let allow = details
        .as_ref()
        .and_then(|_| pick(PermissionOptionKind::AllowOnce));
    let reject = pick(PermissionOptionKind::RejectOnce);
    let (tx, rx) = oneshot::channel();
    let _waiting = sink(Interaction::Approval {
        title,
        details,
        can_allow: allow.is_some(),
        can_reject: reject.is_some(),
        reply: tx,
    });
    match rx.await.ok()? {
        Decision::AllowOnce => allow,
        Decision::RejectOnce => reject,
        Decision::Cancel => None,
    }
}
