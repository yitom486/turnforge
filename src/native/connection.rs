use super::{
    interaction::{Callbacks, RouterGuard, TurnRouter, apply_direct_acp, apply_direct_codex},
    *,
};
use crate::{UsageScope, UsageSnapshot};
use acp_client::adapters::events::{SessionEvent, Subscription};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) enum RawConnection {
    Codex(Box<codex::Conversation>, bool),
    Acp(Box<stdio::Connection>),
}

impl RawConnection {
    pub(super) fn native_id(&self) -> &str {
        match self {
            Self::Codex(c, _) => &c.opened().id,
            Self::Acp(c) => &c.opened().id,
        }
    }

    pub(super) fn is_live(&mut self) -> bool {
        match self {
            Self::Codex(c, _) => c.is_live(),
            Self::Acp(c) => c.is_live(),
        }
    }

    pub(super) async fn disconnect(self) -> Result<(), ClientError> {
        match self {
            Self::Codex(c, _) => c.disconnect().await,
            Self::Acp(c) => c.disconnect().await,
        }
    }
}

pub(super) struct WarmConnection {
    // A prepared session has never had a receipt or prompt. Only a New
    // claim may adopt it. A bound thread always requires an exact native ID.
    pub unbound: bool,
    pub conn: RawConnection,
    pub fingerprint: [u8; 32],
    pub router: Arc<TurnRouter>,
}

impl WarmConnection {
    pub(super) async fn disconnect(self) -> Result<(), ClientError> {
        self.conn.disconnect().await
    }
}

pub(super) struct PoolLease {
    pub warm: Rc<RefCell<Option<WarmConnection>>>,
    pub fingerprint: [u8; 32],
    pub router: Arc<TurnRouter>,
    pub _guard: RouterGuard,
    pub keep_alive: Arc<AtomicBool>,
    pub reused: bool,
}

#[derive(Clone, Copy)]
enum RunState {
    NotRun,
    Completed,
    ConfirmedCancel,
    Uncertain,
}

pub(super) struct Session {
    capture: Option<history::Capture>,
    connection: Option<RawConnection>,
    shared: Rc<Shared>,
    steer: Option<codex::SteeringReceiver>,
    lease: Option<PoolLease>,
    run_state: RunState,
}

pub(super) async fn open_one_shot(
    launch: Launch,
    callbacks: Callbacks,
    cwd: &Path,
    mode: OpenMode<'_>,
    steer: Option<codex::SteeringReceiver>,
    shared: Rc<Shared>,
) -> Result<Session, Error> {
    let capture = callbacks.capture.clone();
    let connection = open_raw(
        launch,
        CallbackInstall::Direct(callbacks),
        cwd,
        mode,
        &shared,
    )
    .await?;
    Ok(Session {
        capture,
        connection: Some(connection),
        shared,
        steer,
        lease: None,
        run_state: RunState::NotRun,
    })
}

pub(super) async fn open_pooled(
    pool: &pool::PoolContext,
    launch: Launch,
    callbacks: Callbacks,
    cwd: &Path,
    mode: OpenMode<'_>,
    steer: Option<codex::SteeringReceiver>,
    shared: Rc<Shared>,
) -> Result<Session, Error> {
    let capture = callbacks.capture.clone();
    let expected_resume = match mode {
        OpenMode::RestoreOnly(id) | OpenMode::RestoreOrCreate(id) => Some(id),
        OpenMode::New => None,
    };

    let existing = pool.warm.borrow_mut().take();
    if let Some(mut warm) = existing {
        let compatible = match expected_resume {
            None => warm.unbound,
            Some(id) => !warm.unbound && warm.conn.native_id() == id,
        } && warm.fingerprint == pool.fingerprint
            && warm.conn.is_live();
        if compatible {
            pool.note_hit();
            let guard = warm.router.bind(callbacks);
            match prepare_warm(&mut warm.conn, launch, &shared).await {
                Ok(()) => {
                    let lease = pool.lease(warm.router, guard, !warm.unbound);
                    return Ok(Session {
                        capture,
                        connection: Some(warm.conn),
                        shared,
                        steer,
                        lease: Some(lease),
                        run_state: RunState::NotRun,
                    });
                }
                Err(error) => {
                    drop(guard);
                    if warm.conn.is_live() {
                        *pool.warm.borrow_mut() = Some(warm);
                    } else {
                        let _ = warm.disconnect().await;
                    }
                    return Err(error);
                }
            }
        }
        // Incompatible config, different session ID, or dead idle process:
        // disconnect completely before spawning a replacement child.
        let _ = warm.disconnect().await;
    }

    pool.note_miss();
    let router = Arc::new(TurnRouter::default());
    let has_interactions = callbacks.interactions.is_some();
    let review_codex = callbacks.review_codex;
    let guard = router.bind(callbacks);
    let connection = open_raw(
        launch,
        CallbackInstall::Pooled {
            router: router.clone(),
            has_interactions,
            review_codex,
        },
        cwd,
        mode,
        &shared,
    )
    .await?;
    let lease = pool.lease(router, guard, false);
    Ok(Session {
        capture,
        connection: Some(connection),
        shared,
        steer,
        lease: Some(lease),
        run_state: RunState::NotRun,
    })
}

enum CallbackInstall {
    Direct(Callbacks),
    Pooled {
        router: Arc<TurnRouter>,
        has_interactions: bool,
        review_codex: bool,
    },
}

async fn open_acp(
    setup: AcpSetup,
    install: CallbackInstall,
    cwd: &Path,
    mode: OpenMode<'_>,
    media: Option<&input::Media>,
) -> Result<RawConnection, Error> {
    let AcpSetup {
        dialect,
        config,
        options,
        settings,
    } = setup;
    let services = stdio::ClientServices::default().dialect(dialect);
    let services = match &install {
        CallbackInstall::Direct(c) if c.capture.is_some() => {
            let capture = c.capture.clone();
            history::Capture::acp(services, move || capture.clone())
        }
        CallbackInstall::Pooled { router, .. } if router.capture().is_some() => {
            let router = router.clone();
            history::Capture::acp(services, move || router.capture())
        }
        _ => services,
    };
    let (options, tool_install) = match install {
        CallbackInstall::Direct(callbacks) => {
            let options = apply_direct_acp(options, &callbacks);
            (options, AcpToolInstall::Direct(callbacks.tools))
        }
        CallbackInstall::Pooled {
            router,
            has_interactions,
            ..
        } => {
            let options = router.install_acp(options, has_interactions);
            (options, AcpToolInstall::Router(router))
        }
    };
    let mut chat =
        stdio::Connection::open_with_services(config, cwd, mode, options, None, services).await?;
    let setup = chat
        .run(async |c| {
            c.apply_settings(settings).await?;
            if let Some(media) = media {
                let caps = c.prompt_capabilities();
                media.check(Some(caps.image), Some(caps.audio))?;
            }
            match tool_install {
                AcpToolInstall::Direct(Some(tools)) => {
                    c.on_tool_event(move |event| tools(event.into()));
                }
                AcpToolInstall::Direct(None) => {}
                AcpToolInstall::Router(router) => {
                    c.on_tool_event(move |event| router.emit_acp_tool(event));
                }
            }
            Ok(())
        })
        .await;
    if let Err(error) = setup {
        chat.disconnect().await?;
        return Err(error.into());
    }
    Ok(RawConnection::Acp(Box::new(chat)))
}

pub(super) async fn prepare_acp(
    setup: AcpSetup,
    callbacks: Callbacks,
    cwd: &Path,
    thread: Option<&str>,
    fingerprint: [u8; 32],
    existing: Option<WarmConnection>,
    warm: &RefCell<Option<WarmConnection>>,
) -> Result<AcpControls, Error> {
    let mut existing = existing;
    if let Some(mut parked) = existing.take() {
        let matches_binding = match thread {
            Some(id) => !parked.unbound && parked.conn.native_id() == id,
            None => parked.unbound,
        };
        if !matches_binding {
            *warm.borrow_mut() = Some(parked);
            return Err(ClientError::Configuration.into());
        }
        if parked.fingerprint == fingerprint && parked.conn.is_live() {
            existing = Some(parked);
        } else {
            parked.disconnect().await?;
        }
    }
    let mut setup = setup;
    let changes = if existing.is_some() {
        std::mem::take(&mut setup.settings)
    } else {
        vec![]
    };
    let mut parked = match existing {
        Some(parked) => parked,
        None => {
            let router = Arc::new(TurnRouter::default());
            let install = CallbackInstall::Pooled {
                router: router.clone(),
                has_interactions: callbacks.interactions.is_some(),
                review_codex: false,
            };
            let guard = router.bind(callbacks);
            let mode = thread.map_or(OpenMode::New, OpenMode::RestoreOnly);
            let conn = open_acp(setup, install, cwd, mode, None).await?;
            drop(guard);
            WarmConnection {
                conn,
                router,
                fingerprint,
                unbound: thread.is_none(),
            }
        }
    };
    let RawConnection::Acp(chat) = &mut parked.conn else {
        parked.disconnect().await?;
        return Err(ClientError::Configuration.into());
    };
    let result = chat
        .run(async |c| {
            c.sync_settings(changes).await?;
            match c
                .wait_for_commands(std::time::Duration::from_millis(120))
                .await
            {
                Ok(_) | Err(ClientError::TimedOut) => Ok(AcpControls::read(c)),
                Err(e) => Err(e),
            }
        })
        .await;
    if result.is_ok() {
        *warm.borrow_mut() = Some(parked);
    } else {
        parked.disconnect().await?;
    }
    Ok(result?)
}

async fn open_raw(
    launch: Launch,
    install: CallbackInstall,
    cwd: &Path,
    mode: OpenMode<'_>,
    shared: &Rc<Shared>,
) -> Result<RawConnection, Error> {
    match launch {
        Launch::Acp(setup) => open_acp(*setup, install, cwd, mode, shared.media.as_ref()).await,
        Launch::Codex(config) => {
            let config = match install {
                CallbackInstall::Direct(callbacks) => apply_direct_codex(*config, callbacks),
                CallbackInstall::Pooled {
                    router,
                    has_interactions,
                    review_codex,
                } => router.install_codex(*config, has_interactions, review_codex),
            };
            let (model, effort) = (config.model.clone(), config.effort.clone());
            let mut chat = codex::Conversation::open(config, cwd, mode).await?;
            let selection = async {
                if let Some(model) = model.as_deref() {
                    if chat
                        .models()
                        .await?
                        .iter()
                        .filter(|m| !m.hidden && m.model == model)
                        .count()
                        != 1
                    {
                        return Err(ClientError::Configuration);
                    }
                    if let Some(level) = effort.as_deref() {
                        chat.select_model(model, level).await?;
                    }
                }
                if let Some(media) = &shared.media {
                    let caps = chat.input_modalities().await?;
                    media.check(caps.image, caps.audio)?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = selection {
                chat.disconnect().await?;
                return Err(error.into());
            }
            shared.model.set(Some(chat.model().to_owned()));
            Ok(RawConnection::Codex(Box::new(chat), model.is_some()))
        }
    }
}

enum AcpToolInstall {
    Direct(Option<interaction::ToolSink>),
    Router(Arc<TurnRouter>),
}

async fn prepare_warm(
    conn: &mut RawConnection,
    launch: Launch,
    shared: &Rc<Shared>,
) -> Result<(), Error> {
    match (conn, launch) {
        (RawConnection::Codex(chat, verify), Launch::Codex(config)) => {
            *verify = config.model.is_some();
            if let Some(media) = &shared.media {
                let caps = chat.input_modalities().await?;
                media.check(caps.image, caps.audio)?;
            }
            shared.model.set(Some(chat.model().to_owned()));
            Ok(())
        }
        (RawConnection::Acp(chat), Launch::Acp(setup)) => {
            chat.run(async |c| {
                c.sync_settings(setup.settings).await?;
                if let Some(media) = &shared.media {
                    let caps = c.prompt_capabilities();
                    media.check(Some(caps.image), Some(caps.audio))?;
                }
                Ok(())
            })
            .await?;
            Ok(())
        }
        _ => Err(ClientError::Configuration.into()),
    }
}

impl ports::Session for Session {
    type Error = Error;
    fn id(&self) -> &str {
        self.connection.as_ref().expect("live session").native_id()
    }
    fn run(&mut self, input: &str) -> Result<String, Error> {
        let start = std::time::Instant::now();
        let result = self.execute(input);
        self.run_state = match &result {
            Ok(_) => RunState::Completed,
            Err(Error::Client(ClientError::Cancelled)) => RunState::ConfirmedCancel,
            Err(_) => RunState::Uncertain,
        };
        self.shared
            .meter
            .borrow_mut()
            .finish(start.elapsed(), self.shared.usage.get());
        result
    }
    fn take_parts(&mut self) -> crate::TurnParts {
        self.capture
            .take()
            .map_or_else(Default::default, |s| s.take())
    }
    fn close(mut self) -> Result<(), Error> {
        let Some(mut conn) = self.connection.take() else {
            return Ok(());
        };
        let Some(lease) = self.lease.take() else {
            self.shared.io.block_on(conn.disconnect())?;
            return Ok(());
        };
        let PoolLease {
            warm,
            fingerprint,
            router,
            _guard,
            keep_alive,
            reused,
        } = lease;
        // Detach per-turn callbacks before parking or disconnecting.
        drop(_guard);
        let reusable_outcome = match self.run_state {
            RunState::Completed | RunState::ConfirmedCancel => true,
            RunState::NotRun => reused,
            RunState::Uncertain => false,
        };
        if reusable_outcome
            && keep_alive.load(Ordering::Acquire)
            && self.shared.io.block_on(async { conn.is_live() })
        {
            *warm.borrow_mut() = Some(WarmConnection {
                unbound: false,
                conn,
                fingerprint,
                router,
            });
            return Ok(());
        }
        self.shared.io.block_on(pool::disconnect_raw(conn))?;
        Ok(())
    }
}

impl Session {
    fn execute(&mut self, input: &str) -> Result<String, Error> {
        #[cfg(feature = "chord")]
        self.shared.progress.executing();
        let mut stop = self.shared.stop.clone();
        let cancel = async {
            let _ = stop.wait_for(|s| *s).await;
        };
        let mut output = String::new();
        let emit = |text: &str| {
            output.push_str(text);
            (self.shared.emit)(text);
        };
        let reason = match self.connection.as_mut().expect("live session") {
            RawConnection::Codex(chat, verify) => {
                if let Some(media) = &self.shared.media {
                    let blocks = media.take(input)?;
                    self.shared.io.block_on(self.shared.observe(
                        chat.subscribe(),
                        chat.prompt_blocks_until(blocks, cancel, emit),
                    ))?;
                } else {
                    let steering = self.steer.take().ok_or(ClientError::SessionClosed)?;
                    self.shared.io.block_on(self.shared.observe(
                        chat.subscribe(),
                        chat.prompt_steerable(input, steering, cancel, emit),
                    ))?;
                }
                // A resumed thread has no known starting snapshot. Keep the
                // server's cumulative interval explicit instead of treating it
                // as a new turn, or fabricating a delta from the last call.
                let turn = chat.turn_usage();
                let (scope, usage) = match turn.as_ref() {
                    Some(t) => (UsageScope::Turn, Some(t)),
                    None => (UsageScope::Session, chat.token_usage().map(|u| &u.total)),
                };
                if let Some(u) = usage {
                    record(
                        &self.shared,
                        chat.context_usage(),
                        scope,
                        UsageSnapshot {
                            input_tokens: u.input_tokens.try_into().ok(),
                            output_tokens: u.output_tokens.try_into().ok(),
                            total_tokens: u.total_tokens.try_into().ok(),
                            reasoning_tokens: u.reasoning_output_tokens.try_into().ok(),
                            cached_read_tokens: u.cached_input_tokens.try_into().ok(),
                            cached_write_tokens: chat
                                .reported_cache_write(turn.is_some())
                                .then(|| u.cache_write_input_tokens.try_into().ok())
                                .flatten(),
                            ..Default::default()
                        },
                    );
                }
                if *verify && self.shared.io.block_on(chat.verify_selection()).is_err() {
                    self.shared.verification_failed.set(true);
                }
                stdio::StopReason::EndTurn
            }
            RawConnection::Acp(connection) => {
                self.shared.io.block_on(connection.run(async |chat| {
                    let blocks = match &self.shared.media {
                        Some(media) => media.take(input)?,
                        None => vec![input.to_owned().into()],
                    };
                    let reason = self
                        .shared
                        .observe(
                            chat.subscribe(),
                            chat.prompt_blocks_until(blocks, cancel, emit),
                        )
                        .await?;
                    self.shared.controls.set(Some(AcpControls::read(chat)));
                    let usage = chat.token_usage();
                    record(
                        &self.shared,
                        chat.context_usage(),
                        UsageScope::Snapshot,
                        UsageSnapshot {
                            input_tokens: usage.and_then(|u| u.input_tokens.try_into().ok()),
                            output_tokens: usage.and_then(|u| u.output_tokens.try_into().ok()),
                            total_tokens: usage.and_then(|u| u.total_tokens.try_into().ok()),
                            reasoning_tokens: usage.and_then(|u| u.thought_tokens?.try_into().ok()),
                            cached_read_tokens: usage
                                .and_then(|u| u.cached_read_tokens?.try_into().ok()),
                            cached_write_tokens: usage
                                .and_then(|u| u.cached_write_tokens?.try_into().ok()),
                            ..Default::default()
                        },
                    );
                    Ok(reason)
                }))?
            }
        };
        let stop = Stop::annotate(reason, &mut output, self.shared.note)?;
        self.shared.reason.set(stop);
        Ok(output)
    }
}

fn record(
    shared: &Shared,
    context: Option<(u64, u64)>,
    scope: UsageScope,
    mut usage: UsageSnapshot,
) {
    if let Some((used, limit)) = context.filter(|(_, cap)| *cap > 0) {
        shared.publish_context(used, limit);
        usage.context_used = used.try_into().ok();
        usage.context_limit = limit.try_into().ok();
    }
    shared.usage.set(Some((scope, usage)));
}

impl Shared {
    fn publish_context(&self, used: u64, capacity: u64) {
        #[cfg(feature = "chord")]
        self.meter.borrow_mut().context(used, capacity);
        if capacity > 0
            && let Some(send) = &self.context
            && self.last_context.replace(Some((used, capacity))) != Some((used, capacity))
        {
            send(used, capacity);
        }
    }

    fn event(&self, event: SessionEvent) {
        match event {
            SessionEvent::Tool { id, status } => self.meter.borrow_mut().tool(&id, status),
            SessionEvent::Context { used, capacity } => self.publish_context(used, capacity),
            _ => {}
        }
    }

    // Always drive the prompt, even after lag or closure. A single poll can
    // produce both tool updates and the result, so drain the queued tail.
    async fn observe<T>(&self, mut events: Subscription, turn: impl Future<Output = T>) -> T {
        use tokio::sync::broadcast::error::{RecvError, TryRecvError};
        tokio::pin!(turn);
        let result = loop {
            tokio::select! {
                result = &mut turn => break result,
                event = events.recv() => match event {
                    Ok(event) => self.event(event),
                    Err(RecvError::Closed) => return turn.await,
                    Err(RecvError::Lagged(_)) => self.meter.borrow_mut().lagged(),
                }
            }
        };
        for _ in 0..events.len() {
            match events.try_recv() {
                Ok(event) => self.event(event),
                Err(TryRecvError::Lagged(_)) => self.meter.borrow_mut().lagged(),
                Err(_) => break,
            }
        }
        result
    }
}
