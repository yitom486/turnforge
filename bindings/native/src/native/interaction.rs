//! One-shot, per-job replies. Never send these requests to an observation channel.
use super::{Agent, Launch, PermissionOptionKind, codex, stdio};
use std::sync::Arc;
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

impl Agent {
    /// Explicitly replaces ACP review/form callbacks and Codex question/form
    /// callbacks. Keep the sink nonblocking. Existing automatic permission rules
    /// and the Codex sandbox and approval policy are unchanged.
    pub fn with_interactions(mut self, send: impl Fn(Interaction) + Send + Sync + 'static) -> Self {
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
        self.launch = match self.launch {
            Launch::Acp(mut a) => {
                a.options = acp(a.options, sink);
                Launch::Acp(a)
            }
            Launch::Codex(c) => Launch::Codex(Box::new(codex_inputs(*c, sink))),
        };
        self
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
