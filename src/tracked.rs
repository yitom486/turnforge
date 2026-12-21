//! Direct and explicitly claimed turns on a host-configured group. No background scheduler.
mod interactions;
#[cfg(feature = "runtime-mcp")]
mod mcp;
use crate::{
    Harness, Key, Start, Ticket, UsageScope, UsageSnapshot as Measurement,
    native::{ClientError, Error, Stop, default_note},
    ports::ExecutionStore,
    runtime::*,
};
use acp_client::prompt::{AudioContent, ImageContent};
use base64::prelude::{BASE64_STANDARD, Engine as _};
pub use interactions::InteractionRequest;
#[cfg(feature = "runtime-mcp")]
pub use mcp::McpConfig;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::Path,
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex},
};

/// Choose the exact operation to use when an existing binding needs to be reopened.
#[derive(Clone, Copy)]
pub enum Restore {
    Resume,
    Load,
}

/// A replay has no live handle and contributes no new usage.
#[must_use]
pub enum Submission {
    Replay(String),
    Live { handle: TurnHandle, run: Run },
}

#[cfg(feature = "chord")]
impl Submission {
    /// A historical replay has no new measurements.
    pub fn metrics(&self) -> Option<crate::native::MetricsObserver> {
        match self {
            Self::Replay(_) => None,
            Self::Live { run, .. } => Some(run.metrics.clone()),
        }
    }

    /// Read-only phase feed. The owner must still drive the live future once.
    pub fn observed(self) -> (Self, crate::native::TurnObserver) {
        use crate::native::{Phase, progress::Worker};
        let observer = match &self {
            Self::Replay(_) => {
                let worker = Worker(Default::default());
                let view = worker.0.observer();
                worker.finish_phase(Phase::Replayed);
                view
            }
            Self::Live { run, .. } => run.observer.clone(),
        };
        (self, observer)
    }
}

/// Poll on the owning local executor. Keep the handle even on error.
pub struct Run {
    inner: Pin<Box<dyn Future<Output = Result<Receipt, Error>>>>,
    #[cfg(feature = "chord")]
    observer: crate::native::TurnObserver,
    #[cfg(feature = "chord")]
    metrics: crate::native::MetricsObserver,
}

impl Future for Run {
    type Output = Result<Receipt, Error>;
    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        self.inner.as_mut().poll(cx)
    }
}

impl Run {
    /// Convert to the boxed future used by earlier previews without another allocation.
    pub fn into_boxed(self) -> Pin<Box<dyn Future<Output = Result<Receipt, Error>>>> {
        self.inner
    }

    /// Retain the pinned future interface for callers driving turns manually.
    pub fn as_mut(&mut self) -> Pin<&mut dyn Future<Output = Result<Receipt, Error>>> {
        self.inner.as_mut()
    }
}

#[derive(Debug)]
pub struct Receipt {
    pub output: String,
    pub report: TurnReport,
    pub stop: Stop,
}

/// Restricted access to one native route. No prompt, queue or lifecycle operations.
/// The runtime validates idle state and protocol support on each call.
pub struct RouteControls<'g, 'a> {
    group: &'g mut SessionGroup<'a>,
    id: &'g SessionId,
    #[cfg(feature = "runtime-mcp")]
    scope: Option<&'g mut mcp::Scope>,
}

impl RouteControls<'_, '_> {
    pub fn capabilities(&mut self) -> Result<CapabilitySnapshot, ClientError> {
        self.group.capabilities(self.id)
    }

    pub async fn model_ids(&mut self) -> Result<Vec<String>, ClientError> {
        self.group.model_ids(self.id).await
    }

    pub async fn select_model(&mut self, model: &str) -> Result<(), ClientError> {
        self.group.select_model(self.id, model).await
    }

    pub async fn set_thinking(&mut self, value: &str) -> Result<(), ClientError> {
        self.group.set_thinking(self.id, value).await
    }

    pub async fn set_mode(&mut self, mode: &str) -> Result<(), ClientError> {
        self.group.set_mode(self.id, mode).await
    }

    pub async fn set_config_option(
        &mut self,
        key: &str,
        value: impl Into<crate::native::stdio::SessionConfigOptionValue>,
    ) -> Result<(), ClientError> {
        self.group.set_config_option(self.id, key, value).await
    }

    pub async fn command_names(&mut self) -> Result<Option<Vec<String>>, ClientError> {
        self.group.command_names(self.id).await
    }
}

#[cfg(feature = "codex-reconcile")]
type Checkpoint<S> = fn(&mut Harness<S>, &Ticket, &str) -> crate::Result<()>;

struct LiveStream {
    meter: crate::native::metrics::Meter,
    #[cfg(feature = "chord")]
    progress: crate::native::progress::Progress,
    request: String,
    output: String,
}
type Streams = Arc<Mutex<HashMap<SessionId, LiveStream>>>;

#[cfg(feature = "native-events")]
type NativeHandler = Arc<dyn Fn(&Key, &str, NativeEvent<'_>) + Send + Sync>;

type QueueClaim = Arc<dyn Fn(&str) + Send + Sync>;

/// One trust boundary, workspace and principal. Use a different group for every account.
/// The profile must also identify the CLI, protocol, configuration and native storage.
#[must_use = "drain all live turns, then disconnect"]
pub struct TrackedGroup<'a, S> {
    group: SessionGroup<'a>,
    ledger: Rc<RefCell<Harness<S>>>,
    profile: String,
    principal: String,
    restore: Restore,
    streams: Streams,
    #[cfg(feature = "native-events")]
    native_handler: Option<NativeHandler>,
    claim: Option<QueueClaim>,
    binding: interactions::Binding,
    #[cfg(feature = "runtime-mcp")]
    mcp: mcp::Routes,
    note: fn(Stop) -> String,
    abandoned: Rc<RefCell<Vec<SessionId>>>,
    #[cfg(feature = "codex-reconcile")]
    checkpoint: Option<Checkpoint<S>>,
}

// Drop before polling releases only the opening reservation. Once bound, a lost
// future is always left pending, even if no bytes were observed by the host.
struct Opening<S: ExecutionStore> {
    ledger: Rc<RefCell<Harness<S>>>,
    ticket: Option<Ticket>,
    fresh: Option<SessionId>,
    abandoned: Rc<RefCell<Vec<SessionId>>>,
}
impl<S: ExecutionStore> Opening<S> {
    fn bind(mut self, id: &SessionId) -> Result<Ticket, Error> {
        self.ledger
            .borrow_mut()
            .bind(self.ticket.as_ref().unwrap(), &id.0)?;
        Ok(self.ticket.take().unwrap())
    }
}
impl<S: ExecutionStore> Drop for Opening<S> {
    fn drop(&mut self) {
        if let Some(ticket) = &self.ticket {
            if let Some(id) = self.fresh.take() {
                // Drop cannot await the protocol close. Never retire a restored route.
                self.abandoned.borrow_mut().push(id);
            }
            // A storage failure leaves the opening pending for explicit reconciliation.
            let _ = self.ledger.borrow_mut().cancel_open(ticket);
        }
    }
}

// NativePayload::Finished is not emitted when the host drops an in-flight
// future. Preserve positive delivery observations but never authorize retry.
struct Interrupted<'a, S: ExecutionStore> {
    ledger: &'a RefCell<Harness<S>>,
    ticket: &'a Ticket,
    handle: &'a TurnHandle,
    armed: bool,
}

impl<S: ExecutionStore> Drop for Interrupted<'_, S> {
    fn drop(&mut self) {
        if self.armed
            && !std::thread::panicking()
            && let Ok(mut ledger) = self.ledger.try_borrow_mut()
        {
            let mut observed = terminal(&self.handle.snapshot());
            observed.outcome = crate::TurnOutcome::Unknown;
            // If the store is unavailable, the bound receipt still blocks new sends.
            let _ = ledger.settle_turn(self.ticket, observed, None);
        }
    }
}

struct Stream(Streams, SessionId);
impl Stream {
    fn take(&self) -> Option<LiveStream> {
        self.0.lock().unwrap().remove(&self.1)
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.take();
    }
}

impl<'a, S: ExecutionStore + 'static> TrackedGroup<'a, S> {
    /// Supply a freshly configured empty group. This installs the single update sink.
    /// Only updates during a live prompt are forwarded, never replayed load history.
    pub fn new(
        mut group: SessionGroup<'a>,
        ledger: Harness<S>,
        profile: String,
        principal: String,
        restore: Restore,
        send: impl Fn(SessionNotification) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if profile.trim().is_empty()
            || principal.trim().is_empty()
            || !group.session_ids().is_empty()
        {
            return Err(ClientError::Configuration.into());
        }
        let streams = Streams::default();
        let sink = streams.clone();
        group.on_update(move |note| {
            {
                let mut map = sink.lock().unwrap();
                let Some(stream) = map.get_mut(&note.session_id) else {
                    return;
                };
                match &note.update {
                    SessionUpdate::AgentMessageChunk(chunk) => {
                        if let ContentBlock::Text(t) = &chunk.content {
                            stream.output.push_str(&t.text);
                        }
                    }
                    SessionUpdate::ToolCall(t) => {
                        stream.meter.tool(&t.tool_call_id.0, Some(t.status))
                    }
                    SessionUpdate::ToolCallUpdate(t) => {
                        stream.meter.tool(&t.tool_call_id.0, t.fields.status)
                    }
                    #[cfg(feature = "chord")]
                    SessionUpdate::UsageUpdate(u) => stream.meter.context(u.used, u.size),
                    _ => {}
                }
            }
            send(note);
        });
        Ok(Self {
            group,
            ledger: Rc::new(RefCell::new(ledger)),
            profile,
            principal,
            restore,
            streams,
            #[cfg(feature = "native-events")]
            native_handler: None,
            claim: None,
            binding: Default::default(),
            #[cfg(feature = "runtime-mcp")]
            mcp: Default::default(),
            note: default_note,
            abandoned: Default::default(),
            #[cfg(feature = "codex-reconcile")]
            checkpoint: None,
        })
    }

    /// Opt in to private provider payloads for future turns. The callback receives
    /// the logical key, request ID and borrowed event. Copy only authorized fields.
    /// Finished precedes durable settlement. Do not log, block or count updates twice.
    #[cfg(feature = "native-events")]
    pub fn with_native_events(
        mut self,
        send: impl Fn(&Key, &str, NativeEvent<'_>) + Send + Sync + 'static,
    ) -> Self {
        self.native_handler = Some(Arc::new(send));
        self
    }

    /// Use the same receipt annotation as Agent::with_stop_note. Live text is unchanged.
    pub fn with_stop_note(mut self, note: fn(Stop) -> String) -> Self {
        self.note = note;
        self
    }

    /// Deliver the actual text of an atomically claimed queue head before attaching or prompting.
    /// No callback on a mismatch, direct send, or replay. This is not delivery confirmation.
    pub fn with_queue_claim(mut self, claimed: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.claim = Some(Arc::new(claimed));
        self
    }

    /// Subscribe before polling a live run. This bounded feed may lag.
    pub fn subscribe(&self, id: &SessionId) -> Result<Subscription, ClientError> {
        self.group.subscribe(id)
    }

    pub fn children(&self, id: &SessionId) -> Result<Vec<ChildSession>, ClientError> {
        self.group.children(id)
    }

    #[cfg(feature = "runtime-events")]
    pub fn tasks(&self, id: &SessionId) -> Result<Vec<TaskActivity>, ClientError> {
        self.group.tasks(id)
    }

    /// Lookup does not need a live route. Enforce the same identity as start.
    pub fn turn_evidence(
        &self,
        key: &Key,
        request: &str,
    ) -> Result<Option<crate::TurnEvidence>, Error> {
        self.check_owner(key)?;
        Ok(self
            .ledger
            .borrow()
            .turn_evidence(key, &self.profile, request)?)
    }

    fn check_owner(&self, key: &Key) -> Result<(), Error> {
        let [workspace, principal, _, _] = key.parts();
        let cwd = Path::new(workspace);
        if !cwd.is_absolute() {
            return Err(ClientError::RelativeDirectory.into());
        }
        if self.group.workspace().as_os_str() != cwd.as_os_str() || self.principal != principal {
            return Err(crate::Error::RuntimeMismatch.into());
        }
        Ok(())
    }

    pub fn capabilities(&mut self, id: &SessionId) -> Result<CapabilitySnapshot, ClientError> {
        self.group.capabilities(id)
    }
    pub fn actions(&mut self, id: &SessionId) -> Result<Actions, ClientError> {
        actions(&mut self.group, id)
    }
    /// Scope controls to this group and ID. No raw session or prompt handle escapes.
    pub fn controls<'g>(&'g mut self, id: &'g SessionId) -> RouteControls<'g, 'a> {
        RouteControls {
            group: &mut self.group,
            #[cfg(feature = "runtime-mcp")]
            scope: self.mcp.open.get_mut(id),
            id,
        }
    }

    /// Includes reserved turns whose futures have not yet been polled.
    pub fn active_turns(&mut self) -> Vec<Execution> {
        self.group.active_turns()
    }

    /// Number of new local signals only. Drive every run to completion and
    /// inspect its own evidence before disconnecting the shared transport.
    pub fn cancel_active(&mut self) -> usize {
        self.group.cancel_active()
    }

    pub async fn release(&mut self, id: &SessionId) -> Result<(), ClientError> {
        self.group.release(id).await?;
        #[cfg(feature = "runtime-mcp")]
        self.mcp.open.remove(id);
        self.abandoned.borrow_mut().retain(|old| old != id);
        Ok(())
    }

    /// Close fresh routes abandoned before binding. Also run before attaching
    /// another route. A failed close stays pending unless already detached.
    pub async fn release_abandoned(&mut self) -> Result<(), ClientError> {
        loop {
            let next = self.abandoned.borrow().last().cloned();
            let Some(id) = next else { return Ok(()) };
            if self.group.session_state(&id) == SessionState::Missing {
                #[cfg(feature = "runtime-mcp")]
                self.mcp.open.remove(&id);
                self.abandoned.borrow_mut().pop();
            } else {
                self.release(&id).await?;
            }
        }
    }
    /// Drain the futures first. Closing a shared process can affect every active turn.
    pub async fn disconnect(self) -> Result<(), ClientError> {
        self.group.disconnect().await
    }

    async fn attach(
        &mut self,
        key: &Key,
        resume: Option<String>,
    ) -> Result<SessionId, ClientError> {
        self.release_abandoned().await?;
        let saved = resume.map(SessionId::new);
        if let Some(id) = &saved {
            match self.group.session_state(id) {
                SessionState::Busy => return Err(ClientError::SessionAlreadyOpen),
                SessionState::Invalid => return Err(ClientError::SessionClosed),
                SessionState::Ready => {
                    #[cfg(feature = "runtime-mcp")]
                    self.mcp.check_owner(key, id)?;
                    return Ok(id.clone());
                }
                SessionState::Missing => (),
            }
        }
        let cwd = Path::new(key.parts()[0]);
        #[cfg(feature = "runtime-mcp")]
        let (servers, scope) = self.mcp.resolve(key)?;
        #[cfg(not(feature = "runtime-mcp"))]
        let servers = vec![];
        let id = match saved {
            None => {
                self.group
                    .new_session(NewSessionRequest::new(cwd).mcp_servers(servers))
                    .await?
                    .session_id
            }
            Some(id) => {
                match self.restore {
                    Restore::Resume => {
                        self.group
                            .resume_session(
                                ResumeSessionRequest::new(id.clone(), cwd).mcp_servers(servers),
                            )
                            .await?;
                    }
                    Restore::Load => {
                        self.group
                            .load_session(
                                LoadSessionRequest::new(id.clone(), cwd).mcp_servers(servers),
                            )
                            .await?;
                    }
                }
                id
            }
        };
        #[cfg(feature = "runtime-mcp")]
        if let Some(scope) = scope {
            self.mcp.open.insert(id.clone(), scope);
        }
        self.binding.opened(&id);
        Ok(id)
    }

    /// Bind a direct receipt to text followed by the ordered attachment snapshots.
    /// The returned future does not borrow the group. No automatic resends.
    pub async fn start(
        &mut self,
        key: &Key,
        request: &str,
        text: &str,
        attachments: &[crate::Attachment],
    ) -> Result<Submission, Error> {
        self.start_with_controls(key, request, text, attachments, async |_| Ok(()))
            .await
    }

    /// Configure the attached route before input preflight and durable binding.
    /// Skipped for replay. A failed change blocks the prompt, but earlier changes
    /// on a restored session may remain in effect. Finish this future before shutdown.
    ///
    /// ```no_run
    /// # use turnforge::{Key, native::Error, ports::ExecutionStore, tracked::{Submission, TrackedGroup}};
    /// # async fn submit<S: ExecutionStore + 'static>(jobs: &mut TrackedGroup<'_, S>, key: &Key, model: &str, effort: &str) -> Result<Submission, Error> {
    /// let submission = jobs.start_with_controls(key, "request-1", "Review", &[], async |mut route| {
    ///     route.select_model(model).await?;
    ///     route.set_thinking(effort).await
    /// }).await?;
    /// // Return to the owner, which must drive each live run future exactly once.
    /// # Ok(submission)
    /// # }
    /// ```
    pub async fn start_with_controls(
        &mut self,
        key: &Key,
        request: &str,
        text: &str,
        attachments: &[crate::Attachment],
        configure: impl AsyncFnOnce(RouteControls<'_, 'a>) -> Result<(), ClientError>,
    ) -> Result<Submission, Error> {
        self.check_owner(key)?;
        let start = self.ledger.borrow_mut().begin_with_images(
            key,
            &self.profile,
            request,
            text,
            attachments,
        )?;
        self.dispatch(
            key,
            request,
            start,
            || Ok(content(text, attachments)),
            configure,
        )
        .await
    }

    /// Use the same receipt format as Agent::start. Single attachments leave
    /// only their metadata in the input receipt. No implicit queue fallback.
    pub async fn start_submission(
        &mut self,
        key: &Key,
        request: &str,
        submission: crate::native::Submission,
    ) -> Result<Submission, Error> {
        self.start_submission_with_controls(key, request, submission, async |_| Ok(()))
            .await
    }

    pub async fn start_submission_with_controls(
        &mut self,
        key: &Key,
        request: &str,
        submission: crate::native::Submission,
        configure: impl AsyncFnOnce(RouteControls<'_, 'a>) -> Result<(), ClientError>,
    ) -> Result<Submission, Error> {
        self.check_owner(key)?;
        let (input, media) = crate::native::input::prepare(submission)?;
        let Some(input) = input else {
            return self.start_next_with_controls(key, request, configure).await;
        };
        let start = self
            .ledger
            .borrow_mut()
            .begin(key, &self.profile, request, &input)?;
        self.dispatch(
            key,
            request,
            start,
            || match media {
                Some(media) => media.take(&input),
                None => Ok(content(&input, &[])),
            },
            configure,
        )
        .await
    }

    /// Explicitly claim the expected FIFO head. No implicit enqueue or retry.
    pub async fn start_next(&mut self, key: &Key, expected: &str) -> Result<Submission, Error> {
        self.start_next_with_controls(key, expected, async |_| Ok(()))
            .await
    }

    /// Only apply session settings after the host-authorized head is claimed.
    pub async fn start_next_with_controls(
        &mut self,
        key: &Key,
        expected: &str,
        configure: impl AsyncFnOnce(RouteControls<'_, 'a>) -> Result<(), ClientError>,
    ) -> Result<Submission, Error> {
        self.check_owner(key)?;
        let claim = self
            .ledger
            .borrow_mut()
            .claim_expected(key, &self.profile, expected)?
            .ok_or(Error::QueueChanged)?;
        if claim.request != expected {
            self.ledger.borrow_mut().cancel_open(&claim.ticket)?;
            return Err(Error::QueueChanged);
        }
        if let Some(claimed) = &self.claim {
            claimed(&claim.input);
        }
        let start = Start::Ready {
            ticket: claim.ticket,
            resume: claim.resume,
        };
        self.dispatch(
            key,
            expected,
            start,
            || Ok(content(&claim.input, &claim.images)),
            configure,
        )
        .await
    }

    async fn dispatch(
        &mut self,
        key: &Key,
        request: &str,
        start: Start,
        blocks: impl FnOnce() -> Result<Vec<ContentBlock>, ClientError>,
        configure: impl AsyncFnOnce(RouteControls<'_, 'a>) -> Result<(), ClientError>,
    ) -> Result<Submission, Error> {
        let (ticket, resume) = match start {
            Start::Replay { output } => return Ok(Submission::Replay(output)),
            Start::Ready { ticket, resume } => (ticket, resume),
        };
        let mut opening = Opening {
            abandoned: self.abandoned.clone(),
            fresh: None,
            ledger: self.ledger.clone(),
            ticket: Some(ticket),
        };
        let blocks = blocks()?;
        acp_client::prompt::validate(&blocks)?;
        let fresh = resume.is_none();
        let id = self.attach(key, resume).await?;
        opening.fresh = fresh.then(|| id.clone());
        let req = PromptRequest::new(id.clone(), blocks);
        // acp-client captures the observer per start_turn. A retained connection
        // must not attribute later activity to a completed or dropped request.
        #[cfg(feature = "native-events")]
        let route = self.native_handler.clone().map(|send| {
            let route = Arc::new((key.clone(), request.to_owned(), id.clone()));
            let live = Arc::downgrade(&route);
            self.group.on_native_event(move |event| {
                let Some(active) = live.upgrade() else { return };
                let (key, request, session) = active.as_ref();
                if event.session_id == session.0.as_ref() {
                    send(key, request, event);
                }
            });
            route
        });
        let prepared = async {
            #[cfg(feature = "runtime-mcp")]
            self.controls(&id).prepare_mcp().await?;
            configure(self.controls(&id)).await?;
            if req
                .prompt
                .iter()
                .any(|block| !matches!(block, ContentBlock::Text(_)))
            {
                self.group.preflight(&req).await?;
            }
            #[cfg(feature = "runtime-mcp")]
            if self.mcp.open.get(&id).is_some_and(|s| s.probe) {
                self.controls(&id).ensure_mcp().await?;
            }
            self.group.start_turn(req)
        }
        .await;
        let (handle, future) = match prepared {
            Ok(turn) => turn,
            Err(error) => {
                drop(opening);
                if fresh {
                    self.release(&id).await?;
                }
                return Err(error.into());
            }
        };
        let ledger = self.ledger.clone();
        let note = self.note;
        let request = request.to_owned();
        let stream = Stream(self.streams.clone(), id.clone());
        let meter = crate::native::metrics::Meter::new();
        #[cfg(feature = "chord")]
        let metrics = meter.observer();
        let evidence = handle.clone();
        #[cfg(feature = "runtime-mcp")]
        let revocation = self.mcp.open.get(&id).map(|scope| scope.revocation.clone());
        #[cfg(feature = "codex-reconcile")]
        let checkpoint = self.checkpoint.filter(|_| {
            self.group
                .capabilities(&id)
                .is_ok_and(|caps| caps.protocol == Protocol::Codex)
        });
        #[cfg(feature = "chord")]
        let worker = crate::native::progress::Worker(Default::default());
        #[cfg(feature = "chord")]
        let observer = worker.0.observer();
        #[cfg(feature = "chord")]
        let progress = worker.0.clone();
        let run = crate::TraceContext::capture().bind(async move {
            #[cfg(feature = "native-events")]
            let _route = route;
            // A turn may sit unpolled after preflight. Do not bind a revoked
            // opening. Once live, use the native handle and settle its evidence.
            #[cfg(feature = "runtime-mcp")]
            let _registration = if let Some(token) = revocation {
                let cancel = evidence.clone();
                let guard = token.register(move || {
                    cancel.cancel();
                });
                mcp::check(&token)?;
                Some(guard)
            } else {
                None
            };
            let ticket = opening.bind(&id)?;
            let mut interrupted = Interrupted {
                ledger: &ledger,
                ticket: &ticket,
                handle: &evidence,
                armed: true,
            };
            stream.0.lock().unwrap().insert(
                id,
                LiveStream {
                    meter,
                    #[cfg(feature = "chord")]
                    progress,
                    request,
                    output: String::new(),
                },
            );
            let started = std::time::Instant::now();
            #[cfg(feature = "codex-reconcile")]
            let future = async {
                let Some(save) = checkpoint else {
                    return future.await;
                };
                // Observe the first server ID before yielding back to the host.
                // Optional storage failures must not interrupt an in-flight prompt.
                let mut future = future;
                let mut attempted = false;
                std::future::poll_fn(|cx| {
                    let result = future.as_mut().poll(cx);
                    if !attempted
                        && !matches!(result, std::task::Poll::Ready(Ok(_)))
                        && let Some(turn_id) = evidence.snapshot().turn_id
                    {
                        let _ = save(&mut ledger.borrow_mut(), &ticket, &turn_id);
                        attempted = true;
                    }
                    result
                })
                .await
            };
            let result = future.await;
            interrupted.armed = false;
            let observed = terminal(&evidence.snapshot());
            let elapsed = started.elapsed();
            observed.record(elapsed);
            let mut live = stream.take().expect("stream belongs to this active turn");
            live.meter
                .finish(elapsed, result.iter().flat_map(|r| measurements(&r.usage)));
            let report = match result {
                Ok(report) => report,
                Err(error) => {
                    ledger.borrow_mut().settle_turn(&ticket, observed, None)?;
                    return Err(error.into());
                }
            };
            let mut output = live.output;
            let stop = match Stop::annotate(report.response.stop_reason, &mut output, note) {
                Ok(stop) => stop,
                Err(error) => {
                    ledger.borrow_mut().settle_turn(&ticket, observed, None)?;
                    return Err(error.into());
                }
            };
            ledger
                .borrow_mut()
                .settle_turn(&ticket, observed, Some(&output))?;
            Ok(Receipt {
                output,
                report,
                stop,
            })
        });
        #[cfg(feature = "chord")]
        let run = {
            let evidence = handle.clone();
            async move {
                use crate::native::Phase;
                worker.0.executing();
                let result = run.await;
                let phase = match &result {
                    Ok(_) => Phase::Completed,
                    Err(Error::Client(_)) if evidence.snapshot().outcome == Outcome::Cancelled => {
                        Phase::Cancelled
                    }
                    Err(_) => Phase::CheckReceipt,
                };
                worker.finish_phase(phase);
                result
            }
        };
        let run = Run {
            inner: Box::pin(run),
            #[cfg(feature = "chord")]
            metrics,
            #[cfg(feature = "chord")]
            observer,
        };
        Ok(Submission::Live { handle, run })
    }
}

impl<S: crate::ports::PendingTurnStore> TrackedGroup<'_, S> {
    /// Includes active turns. Does not open a connection, probe the CLI or retry.
    pub fn pending_turns(&self, channel: crate::Channel) -> Result<Vec<crate::PendingTurn>, Error> {
        let workspace = self
            .group
            .workspace()
            .to_str()
            .ok_or(crate::Error::Invalid)?;
        Ok(self.ledger.borrow().pending_turns(
            workspace,
            &self.principal,
            channel,
            &self.profile,
        )?)
    }
}

#[cfg(feature = "codex-reconcile")]
impl<S: crate::ports::TurnCheckpointStore + 'static> TrackedGroup<'_, S> {
    /// Explicit opt-in to retaining the native Codex turn ID while unresolved.
    pub fn with_codex_recovery(mut self) -> Self {
        self.checkpoint = Some(Harness::checkpoint_turn);
        self
    }

    /// Read metadata only. Never infer a reply, close the ticket or resend.
    /// Missing evidence, including a legacy receipt, is inconclusive.
    pub async fn inspect_pending(
        &mut self,
        key: &Key,
        request: &str,
    ) -> Result<Option<crate::native::codex::TurnSummary>, Error> {
        self.check_owner(key)?;
        let Some(saved) = self
            .ledger
            .borrow()
            .pending_native_turn(key, &self.profile, request)?
        else {
            return Ok(None);
        };
        let id = self.attach(key, Some(saved.thread.clone())).await?;
        let record = self.group.saved_turn(&id, &saved.turn_id).await?;
        // A host may resolve the receipt while the native query is in flight.
        let current = self
            .ledger
            .borrow()
            .pending_native_turn(key, &self.profile, request)?;
        if current.as_ref() != Some(&saved) {
            return Err(crate::Error::Stale.into());
        }
        Ok(record)
    }
}

fn content(text: &str, attachments: &[crate::Attachment]) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(ContentBlock::from(text.to_owned()));
    }
    for file in attachments {
        let mime = file.info().mime_type.clone();
        let data = BASE64_STANDARD.encode(file.bytes());
        blocks.push(if file.info().is_audio() {
            ContentBlock::Audio(AudioContent::new(data, mime))
        } else {
            ContentBlock::Image(ImageContent::new(data, mime))
        });
    }
    blocks
}

// This conversion is used only after the owning future resolves.
fn terminal(observed: &Execution) -> crate::TurnEvidence {
    use crate::{DispatchStage, TurnOutcome};
    crate::TurnEvidence {
        delivery: match observed.delivery {
            Delivery::NotSent => DispatchStage::NotSent,
            Delivery::Attempted => DispatchStage::Attempted,
            Delivery::Submitted => DispatchStage::Submitted,
            Delivery::Written => DispatchStage::Written,
        },
        accepted: observed.accepted,
        queued: observed.queued,
        running: observed.running,
        outcome: match observed.outcome {
            Outcome::Completed => TurnOutcome::Completed,
            Outcome::Cancelled => TurnOutcome::Cancelled,
            Outcome::CancelUnconfirmed => TurnOutcome::CancelUnconfirmed,
            Outcome::Rejected => TurnOutcome::Rejected,
            Outcome::Failed => TurnOutcome::Failed,
            Outcome::NotSent => TurnOutcome::NotSent,
            _ => TurnOutcome::Unknown,
        },
    }
}

/// Independent measurements. Never add last-call values to turn or session totals.
pub fn measurements(usage: &UsageSnapshot) -> impl Iterator<Item = (UsageScope, Measurement)> + '_ {
    [
        (UsageScope::Turn, usage.turn.as_ref(), None),
        (
            UsageScope::Session,
            usage.session.as_ref(),
            usage.session_cost.as_ref(),
        ),
        (
            UsageScope::Snapshot,
            usage.unscoped.as_ref(),
            usage.unscoped_cost.as_ref(),
        ),
    ]
    .into_iter()
    .filter_map(|(scope, tokens, cost)| {
        let mut m = Measurement::default();
        if let Some(t) = tokens {
            m.input_tokens = t.input_tokens.try_into().ok();
            m.output_tokens = t.output_tokens.try_into().ok();
            m.total_tokens = t.total_tokens.try_into().ok();
            m.reasoning_tokens = t.thought_tokens.and_then(|n| n.try_into().ok());
            m.cached_read_tokens = t.cached_read_tokens.and_then(|n| n.try_into().ok());
            m.cached_write_tokens = t.cached_write_tokens.and_then(|n| n.try_into().ok());
        }
        m.cost_usd = cost
            .filter(|c| c.currency == "USD" && c.amount.is_finite() && c.amount >= 0.0)
            .map(|c| c.amount);
        if scope == UsageScope::Session {
            m.context_used = usage.context.and_then(|(u, _)| u.try_into().ok());
            m.context_limit = usage
                .context_limit
                .or_else(|| usage.context.map(|(_, limit)| limit))
                .filter(|n| *n > 0)
                .and_then(|n| n.try_into().ok());
        }
        (m != Measurement::default()).then_some((scope, m))
    })
    .chain(usage.last_call.iter().filter_map(|call| {
        let m = Measurement {
            total_tokens: call.total_tokens.try_into().ok(),
            input_tokens: call.input_tokens.try_into().ok(),
            output_tokens: call.output_tokens.try_into().ok(),
            reasoning_tokens: call.reasoning_output_tokens.try_into().ok(),
            cached_read_tokens: call.cached_input_tokens.try_into().ok(),
            // Missing cache-write values default to zero in the native decoder.
            cached_write_tokens: i64::try_from(call.cache_write_input_tokens)
                .ok()
                .filter(|n| *n > 0),
            ..Default::default()
        };
        (m != Measurement::default()).then_some((UsageScope::LastCall, m))
    }))
}
