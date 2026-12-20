//! Local typed calls and observations for one host-owned scope.
//!
//! Give each engine, account and session its own host. Bind its trusted runtime
//! in the handler, never select it from command data. No registry, transport,
//! persistence, or Pi wire protocol is involved.
//!
//! ```
//! use turnforge::{CancellationToken, chord::Host};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! enum Request { Capabilities }
//! let host = Host::new("idle", 16, |request, _cancel| async move {
//!     match request { Request::Capabilities => vec!["compact"] }
//! })?;
//! let client = host.reference();
//! let mut events = client.subscribe()?;
//! let mut state = client.watch()?;
//! assert_eq!(*state.borrow_and_update(), "idle");
//! let caps = client.call(Request::Capabilities, &CancellationToken::default()).await?;
//! assert_eq!(caps, ["compact"]);
//! host.set_state("running");
//! host.emit("started");
//! state.changed().await?;
//! assert_eq!(*state.borrow_and_update(), "running");
//! assert_eq!(events.recv().await?, "started");
//! # Ok(())
//! # }
//! ```

use crate::CancellationToken;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Weak},
    time::Instant,
};
use tokio::sync::{broadcast, watch};
use tracing::{Instrument, field::Empty};

type Reply<R> = Pin<Box<dyn Future<Output = R> + Send>>;
type Handler<Q, R> = dyn Fn(Q, CancellationToken) -> Reply<R> + Send + Sync;

struct Endpoint<S, E, Q, R> {
    updates: Publisher<S, E>,
    handler: Box<Handler<Q, R>>,
    outcome: fn(&R) -> &'static str,
    shutdown: CancellationToken,
}

/// Owns the state, event publisher and command handler. Dropping the host
/// revokes references and requests cooperative cancellation of active calls.
pub struct Host<S, E, Q, R>(Arc<Endpoint<S, E, Q, R>>);

/// A capability for one endpoint. Clones share neither mutable cursors nor
/// ownership of the host. Only pass it to authorized callers.
pub struct Reference<S, E, Q, R>(Weak<Endpoint<S, E, Q, R>>);

impl<S, E, Q, R> Clone for Reference<S, E, Q, R> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid event capacity")]
    InvalidCapacity,
    #[error("host closed")]
    Closed,
    #[error("cancelled before dispatch")]
    Cancelled,
}

/// A local snapshot and bounded event publisher without a command handler.
pub struct Publisher<S, E> {
    state: watch::Sender<S>,
    events: broadcast::Sender<E>,
}

/// Read-only view. Each clone has an independent watch cursor. It retains the
/// final snapshot after shutdown, but cannot keep a publisher or handler alive.
pub struct Observer<S, E> {
    state: watch::Receiver<S>,
    events: broadcast::WeakSender<E>,
}

impl<S, E> Clone for Observer<S, E> {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            events: self.events.clone(),
        }
    }
}

impl<S, E: Clone> Publisher<S, E> {
    pub fn new(initial: S, capacity: usize) -> Result<Self, Error> {
        if capacity == 0 || capacity > usize::MAX >> 1 {
            return Err(Error::InvalidCapacity);
        }
        Ok(Self {
            state: watch::Sender::new(initial),
            events: broadcast::Sender::new(capacity),
        })
    }

    pub fn observer(&self) -> Observer<S, E> {
        Observer {
            state: self.state.subscribe(),
            events: self.events.downgrade(),
        }
    }

    pub fn set_state(&self, state: S) {
        self.state.send_replace(state);
    }

    pub fn emit(&self, event: E) -> usize {
        self.events.send(event).unwrap_or(0)
    }
}

impl<S: Clone, E: Clone> Observer<S, E> {
    /// An owned snapshot. No channel lock can be held across UI work.
    pub fn snapshot(&self) -> S {
        self.state.borrow().clone()
    }

    /// Changes may coalesce. A final unread snapshot is delivered before Closed.
    pub async fn changed(&mut self) -> Result<S, Error> {
        self.state.changed().await.map_err(|_| Error::Closed)?;
        Ok(self.state.borrow_and_update().clone())
    }

    /// Future events only. Use snapshot() after a lag notification.
    pub fn subscribe(&self) -> Result<broadcast::Receiver<E>, Error> {
        Ok(self.events.upgrade().ok_or(Error::Closed)?.subscribe())
    }
}

impl<S, E: Clone, Q, R> Host<S, E, Q, R> {
    /// The handler runs on the caller's executor. Use a typed command enum
    /// and a Result reply to preserve engine-specific errors. The host
    /// determines concurrency policy. Tokio rounds capacity up to a power of two.
    pub fn new<F, Fut>(initial: S, capacity: usize, handler: F) -> Result<Self, Error>
    where
        F: Fn(Q, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        Self::build(initial, capacity, handler, |_| "returned")
    }

    fn build<F, Fut>(
        initial: S,
        capacity: usize,
        handler: F,
        outcome: fn(&R) -> &'static str,
    ) -> Result<Self, Error>
    where
        F: Fn(Q, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        Ok(Self(Arc::new(Endpoint {
            updates: Publisher::new(initial, capacity)?,
            handler: Box::new(move |request, cancel| Box::pin(handler(request, cancel))),
            outcome,
            shutdown: CancellationToken::default(),
        })))
    }

    /// A state and event view with no authority to call the command handler.
    pub fn observer(&self) -> Observer<S, E> {
        self.0.updates.observer()
    }

    pub fn reference(&self) -> Reference<S, E, Q, R> {
        Reference(Arc::downgrade(&self.0))
    }

    /// Retain the latest snapshot even when nobody is watching.
    pub fn set_state(&self, state: S) {
        self.0.updates.set_state(state);
    }

    /// Best effort only. Returns the number of active subscribers at send time.
    pub fn emit(&self, event: E) -> usize {
        self.0.updates.emit(event)
    }
}

impl<S, E: Clone, Q, T, Err> Host<S, E, Q, Result<T, Err>> {
    /// Classify typed replies as `ok` or `error` without formatting their contents.
    /// The caller still receives the original inner Result, including its error.
    pub fn with_result_handler<F, Fut>(
        initial: S,
        capacity: usize,
        handler: F,
    ) -> Result<Self, Error>
    where
        F: Fn(Q, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, Err>> + Send + 'static,
    {
        Self::build(initial, capacity, handler, |reply| {
            if reply.is_ok() { "ok" } else { "error" }
        })
    }
}

impl<S, E, Q, R> Drop for Host<S, E, Q, R> {
    fn drop(&mut self) {
        self.0.shutdown.cancel();
    }
}

impl<S, E: Clone, Q, R> Reference<S, E, Q, R> {
    fn endpoint(&self) -> Result<Arc<Endpoint<S, E, Q, R>>, Error> {
        self.0
            .upgrade()
            .filter(|e| !e.shutdown.is_cancelled())
            .ok_or(Error::Closed)
    }

    /// Read the current state with borrow_and_update(), then await changed().
    /// Release the borrow before awaiting or updating the host.
    pub fn watch(&self) -> Result<watch::Receiver<S>, Error> {
        Ok(self.endpoint()?.updates.state.subscribe())
    }

    /// Future events only. Slow consumers receive RecvError::Lagged and can
    /// refresh from watch(). Record durable receipts separately.
    pub fn subscribe(&self) -> Result<broadcast::Receiver<E>, Error> {
        Ok(self.endpoint()?.updates.events.subscribe())
    }

    /// Forward caller and host cancellation to this call only. Once dispatched,
    /// preserve the actual result even if a cancellation request races with it.
    /// Dropping a pending call requests cancellation of its child only. It does
    /// not establish whether an external effect occurred. Await its receipt when possible.
    pub async fn call(&self, request: Q, cancel: &CancellationToken) -> Result<R, Error> {
        let mut call = Call::start();
        let endpoint = match self.endpoint() {
            Ok(endpoint) => endpoint,
            Err(error) => {
                call.finish("closed", false);
                return Err(error);
            }
        };
        let (child, _links) = agentpools::child_linked(&[cancel, &endpoint.shutdown]);
        if child.is_cancelled() {
            call.finish("cancelled", true);
            return Err(Error::Cancelled);
        }
        call.child = Some(child.clone());
        let outcome = endpoint.outcome;
        let reply = call.span.in_scope(|| (endpoint.handler)(request, child));
        drop(endpoint);
        let result = reply.instrument(call.span.clone()).await;
        call.finish(outcome(&result), false);
        Ok(result)
    }
}

// Keep the cancellation guard outside the handler future. Dropping that future
// alone cannot notify work that has already moved to a different task.
struct Call {
    started: Instant,
    span: tracing::Span,
    child: Option<CancellationToken>,
}

impl Call {
    fn start() -> Self {
        Self {
            started: Instant::now(),
            span: tracing::info_span!(target: "turnforge::chord", "chord.call",
                outcome = Empty, elapsed_ms = Empty, cancel_requested = Empty
            ),
            child: None,
        }
    }

    fn finish(&mut self, outcome: &'static str, cancelled: bool) {
        let cancel_requested =
            self.child.take().is_some_and(|token| token.is_cancelled()) || cancelled;
        let elapsed_ms = crate::telemetry::finish(&self.span, self.started, outcome);
        self.span.record("cancel_requested", cancel_requested);
        self.span.in_scope(|| {
            tracing::info!(target: "turnforge::chord", outcome, elapsed_ms, cancel_requested);
        });
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            child.cancel();
            self.finish("dropped", true);
        }
    }
}
