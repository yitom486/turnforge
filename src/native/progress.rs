//! Private per-turn publisher. No commands, content, native IDs or approval handles.
use super::{Error, Interaction, Reply, Stop};
use crate::chord::{Observer, Publisher};
use std::sync::{Arc, Mutex};

/// Display hints only. Executing does not prove receipt by the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Executing,
    WaitingForApproval,
    WaitingForInput,
    Stopping,
    Completed,
    Replayed,
    Cancelled,
    /// Opening the session failed before dispatch, and the ledger released the claim.
    SetupFailed,
    /// The worker did not return a successful or confirmed cancellation receipt.
    CheckReceipt,
}

pub type TurnObserver = Observer<Phase, Phase>;

struct State {
    publisher: Option<Publisher<Phase, Phase>>,
    phase: Phase,
    reviews: usize,
    inputs: usize,
    open_failed: bool,
}

impl State {
    fn publish(&mut self, next: Phase) {
        if let Some(publisher) = &self.publisher
            && self.phase != next
        {
            self.phase = next;
            publisher.set_state(next);
            publisher.emit(next);
        }
    }

    fn refresh(&mut self) {
        if self.phase != Phase::Stopping {
            self.publish(if self.inputs > 0 {
                Phase::WaitingForInput
            } else if self.reviews > 0 {
                Phase::WaitingForApproval
            } else {
                Phase::Executing
            });
        }
    }
}

#[derive(Clone)]
pub(crate) struct Progress(Arc<Mutex<State>>);

impl Default for Progress {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State {
            publisher: Some(Publisher::new(Phase::Connecting, 16).expect("valid event capacity")),
            phase: Phase::Connecting,
            reviews: 0,
            inputs: 0,
            open_failed: false,
        })))
    }
}

impl Progress {
    pub(crate) fn observer(&self) -> TurnObserver {
        self.0
            .lock()
            .unwrap()
            .publisher
            .as_ref()
            .expect("before launch")
            .observer()
    }

    pub(crate) fn executing(&self) {
        self.0.lock().unwrap().refresh();
    }

    pub(super) fn open_failed(&self) {
        self.0.lock().unwrap().open_failed = true;
    }

    pub(super) fn stopping(&self) {
        self.0.lock().unwrap().publish(Phase::Stopping);
    }

    pub(crate) fn waiting(&self, interaction: &Interaction) -> Waiting {
        let review = matches!(interaction, Interaction::Approval { .. });
        let mut state = self.0.lock().unwrap();
        if review {
            state.reviews += 1;
        } else {
            state.inputs += 1;
        }
        state.refresh();
        Waiting(self.clone(), review)
    }

    fn end(&self, phase: Phase) {
        let mut state = self.0.lock().unwrap();
        state.publish(phase);
        // Even a retained cancellation handle must not keep the feed open.
        state.publisher.take();
    }
}

/// Withdrawing an outstanding request also drops its waiting future.
pub(crate) struct Waiting(Progress, bool);
impl Drop for Waiting {
    fn drop(&mut self) {
        let mut state = self.0.0.lock().unwrap();
        if self.1 {
            state.reviews -= 1;
        } else {
            state.inputs -= 1;
        }
        state.refresh();
    }
}

pub(crate) struct Worker(pub(crate) Progress);
impl Worker {
    pub(crate) fn finish_phase(self, phase: Phase) {
        self.0.end(phase);
    }

    pub(super) fn finish(self, result: &Result<Reply, Error>) {
        let open_failed = self.0.0.lock().unwrap().open_failed;
        self.finish_phase(match result {
            Ok(reply) if reply.stop == Stop::Replay => Phase::Replayed,
            Ok(_) => Phase::Completed,
            Err(
                Error::Client(super::ClientError::Cancelled)
                | Error::Ledger(crate::Error::Cancelled),
            ) => Phase::Cancelled,
            // A conflict or a failed cleanup still needs review.
            Err(Error::Client(_)) if open_failed => Phase::SetupFailed,
            Err(_) => Phase::CheckReceipt,
        });
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.0.end(Phase::CheckReceipt);
    }
}
