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
        self.launch = match self.launch {
            Launch::Acp(mut a) => {
                a.options = acp(a.options, sink);
                Launch::Acp(a)
            }
            Launch::Codex(c) => {
                let config = codex_inputs(*c, sink.clone());
                let config = if review_codex {
                    config.with_reviewer(move |r| codex_review(sink.clone(), r))
                } else {
                    config
                };
                Launch::Codex(Box::new(config))
            }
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
