use super::*;
use crate::{UsageScope, UsageSnapshot};
use acp_client::adapters::events::{SessionEvent, Subscription};
use std::path::Path;

enum Connection {
    Codex(Box<codex::Conversation>, bool),
    Acp(Box<stdio::Connection>),
}
pub(super) struct Session {
    connection: Connection,
    shared: Rc<Shared>,
    steer: Option<codex::SteeringReceiver>,
}
pub(super) async fn open(
    launch: Launch,
    cwd: &Path,
    mode: OpenMode<'_>,
    steer: Option<codex::SteeringReceiver>,
    shared: Rc<Shared>,
) -> Result<Session, Error> {
    let connection = match launch {
        Launch::Acp(setup) => {
            let AcpSetup {
                dialect,
                config,
                options,
                settings,
                tools,
            } = *setup;
            let services = stdio::ClientServices::default().dialect(dialect);
            let mut chat =
                stdio::Connection::open_with_services(config, cwd, mode, options, None, services)
                    .await?;
            let setup = chat
                .run(async |c| {
                    for option in settings {
                        option.apply(c).await?;
                    }
                    if let Some(media) = &shared.media {
                        let caps = c.prompt_capabilities();
                        media.check(Some(caps.image), Some(caps.audio))?;
                    }
                    if let Some(tools) = tools {
                        c.on_tool_event(move |event| tools(event.into()));
                    }
                    Ok(())
                })
                .await;
            if let Err(error) = setup {
                chat.disconnect().await?;
                return Err(error.into());
            }
            Connection::Acp(Box::new(chat))
        }
        Launch::Codex(config) => {
            let (model, effort) = (config.model.clone(), config.effort.clone());
            let mut chat = codex::Conversation::open(*config, cwd, mode).await?;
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
            Connection::Codex(Box::new(chat), model.is_some())
        }
    };
    Ok(Session {
        connection,
        shared,
        steer,
    })
}

impl ports::Session for Session {
    type Error = Error;
    fn id(&self) -> &str {
        match &self.connection {
            Connection::Codex(c, _) => &c.opened().id,
            Connection::Acp(c) => &c.opened().id,
        }
    }
    fn run(&mut self, input: &str) -> Result<String, Error> {
        let start = std::time::Instant::now();
        let result = self.execute(input);
        self.shared
            .meter
            .borrow_mut()
            .finish(start.elapsed(), self.shared.usage.get());
        result
    }
    fn close(self) -> Result<(), Error> {
        match self.connection {
            Connection::Codex(c, _) => self.shared.io.block_on(c.disconnect())?,
            Connection::Acp(c) => self.shared.io.block_on(c.disconnect())?,
        }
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
        let reason = match &mut self.connection {
            Connection::Codex(chat, verify) => {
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
            Connection::Acp(connection) => {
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
