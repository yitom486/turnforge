//! Bounded waves of host callbacks. Workers never own a database transaction.
use super::{Harness, attempt};
use crate::{
    Attempt, Error, Evidence, Key, PendingStep, Result, Step, StepAction, StepResult,
    ports::WorkflowStore, telemetry,
};
use std::{sync::mpsc, thread};

impl<S: WorkflowStore> Harness<S> {
    /// Execute one wave with at most `workers` scoped threads. The store also
    /// enforces the workflow-wide limit across hosts. An empty vector means done.
    /// On error, all started callbacks are drained and successful siblings saved.
    pub fn run_ready(
        &mut self,
        key: &Key,
        run: &str,
        workers: u16,
        execute: impl Fn(&Step, &str) -> Result<String> + Sync,
    ) -> Result<Vec<StepResult>> {
        self.run_controlled(key, run, workers, |step, effect, _| execute(step, effect))
    }

    /// Forward attempt.cancel to ACP or another cooperative tool. A timeout never
    /// detaches a worker or authorizes automatic redelivery of an uncertain effect.
    pub fn run_controlled(
        &mut self,
        key: &Key,
        run: &str,
        workers: u16,
        execute: impl Fn(&Step, &str, &Attempt) -> Result<String> + Sync,
    ) -> Result<Vec<StepResult>> {
        telemetry::operation("wave", || self.wave(key, run, workers, execute))
    }

    fn wave(
        &mut self,
        key: &Key,
        run: &str,
        workers: u16,
        execute: impl Fn(&Step, &str, &Attempt) -> Result<String> + Sync,
    ) -> Result<Vec<StepResult>> {
        if workers == 0 {
            return Err(Error::Invalid);
        }
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let mut failure = None;
            let execute = &execute;
            for n in 0..workers {
                let claim =
                    match self.claim_step(key, run) {
                        Ok(Some(claim)) => claim,
                        Ok(None) => break,
                        Err(
                            Error::Pending | Error::RetryDeferred { .. } | Error::BudgetExhausted,
                        ) if n > 0 => break,
                        Err(err) => {
                            failure = Some(err);
                            break;
                        }
                    };
                let span = telemetry::attempt(&claim);
                let ticket = claim.ticket.clone();
                if let Err(err) =
                    span.in_scope(|| self.update_step(key, run, &ticket, StepAction::Dispatch))
                {
                    failure = Some(err);
                    break;
                }
                let sender = tx.clone();
                let trace = telemetry::TraceContext::for_span(span.clone());
                let spawned = thread::Builder::new().spawn_scoped(scope, move || {
                    let result = trace.in_scope(|| {
                        attempt::execute(&claim, |ctx| execute(&claim.step, &claim.effect_id, ctx))
                    });
                    let _ = sender.send((span, claim, result));
                });
                if let Err(err) = spawned {
                    // The callback never started, so this attempt provably had no effect.
                    let reset = self.update_step(key, run, &ticket, StepAction::RetryAfterNoEffect);
                    failure = Some(reset.err().unwrap_or_else(|| Error::Backend(Box::new(err))));
                    break;
                }
            }
            drop(tx);
            let mut completed = Vec::new();
            for (span, claim, result) in rx {
                match span.in_scope(|| self.settle(key, run, claim, result)) {
                    Ok(done) => completed.push(done),
                    Err(err) => {
                        failure.get_or_insert(err);
                    }
                }
            }
            failure.map_or(Ok(completed), Err)
        })
    }

    /// Probe each attempt once, outside transactions. The host must establish
    /// termination and check the external receipt before declaring no effect.
    /// A requeued step is eligible for a later wave, never retried in this call.
    pub fn reconcile_steps(
        &mut self,
        key: &Key,
        run: &str,
        mut probe: impl FnMut(&PendingStep) -> Result<Evidence>,
    ) -> Result<usize> {
        let mut count = 0;
        for pending in self.pending_steps(key, run)? {
            let action = match telemetry::operation("reconcile", || probe(&pending))? {
                Evidence::Unknown => continue,
                Evidence::Expanded { output, tasks } => StepAction::Expand { output, tasks },
                Evidence::Completed(output) => StepAction::Complete { output },
                Evidence::StoppedWithoutEffect if pending.dispatched => {
                    StepAction::RetryAfterNoEffect
                }
                Evidence::StoppedWithoutEffect => StepAction::Release,
            };
            self.update_step(key, run, &pending.ticket, action)?;
            count += 1;
        }
        Ok(count)
    }
}
