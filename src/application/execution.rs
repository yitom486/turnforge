//! Direct and queued calls share exactly one dispatch and recovery protocol.
use super::Harness;
use crate::{
    Claim, Key, Start, Ticket, Turn,
    ports::{ExecutionStore, Runtime, RuntimeError, Session},
};

impl<S: ExecutionStore> Harness<S> {
    pub fn ask<R: Runtime>(
        &mut self,
        key: &Key,
        request: &str,
        input: &str,
        runtime: &R,
    ) -> Result<String, R::Error> {
        crate::telemetry::runtime_turn("ask", || {
            self.ask_observed(key, request, input, &[], runtime)
        })
    }

    pub(crate) fn ask_observed<R: Runtime>(
        &mut self,
        key: &Key,
        request: &str,
        input: &str,
        images: &[crate::Image],
        runtime: &R,
    ) -> Result<(String, &'static str), R::Error> {
        runtime.check_cancelled()?;
        let claim = match self.begin_with_images(key, runtime.profile(), request, input, images)? {
            Start::Replay { output } => return Ok((output, "replayed")),
            Start::Ready { ticket, resume } => Claim {
                ticket,
                resume,
                request: request.into(),
                input: input.into(),
                images: images.to_vec(),
            },
        };
        Ok((self.dispatch(claim, runtime)?.output, "completed"))
    }

    pub fn run_next<R: Runtime>(
        &mut self,
        key: &Key,
        runtime: &R,
    ) -> Result<Option<Turn>, R::Error> {
        crate::telemetry::runtime_turn("run_next", || self.run_next_observed(key, runtime))
    }

    pub(crate) fn run_next_observed<R: Runtime>(
        &mut self,
        key: &Key,
        runtime: &R,
    ) -> Result<(Option<Turn>, &'static str), R::Error> {
        self.run_head(key, runtime, None)
    }

    /// Dispatch the exact queue head authorized by the host.
    pub fn run_expected<R: Runtime>(
        &mut self,
        key: &Key,
        request: &str,
        runtime: &R,
    ) -> Result<Option<Turn>, R::Error> {
        crate::telemetry::runtime_turn("run_next", || self.run_head(key, runtime, Some(request)))
    }

    fn run_head<R: Runtime>(
        &mut self,
        key: &Key,
        runtime: &R,
        expected: Option<&str>,
    ) -> Result<(Option<Turn>, &'static str), R::Error> {
        runtime.check_cancelled()?;
        let head = match expected {
            Some(request) => self.claim_expected(key, runtime.profile(), request)?,
            None => self.claim_next(key, runtime.profile())?,
        };
        match head {
            Some(claim) => Ok((Some(self.dispatch(claim, runtime)?), "completed")),
            None => Ok((None, "empty")),
        }
    }

    fn release_unsent<E: RuntimeError>(&mut self, ticket: &Ticket, error: E) -> Result<Turn, E> {
        if error.is_cancelled() {
            self.confirm_cancel(ticket)?;
        } else {
            self.cancel_open(ticket)?;
        }
        Err(error)
    }

    fn dispatch<R: Runtime>(&mut self, claim: Claim, runtime: &R) -> Result<Turn, R::Error> {
        let mut session = match runtime.open_turn(&claim) {
            Ok(session) => session,
            Err(error) => return self.release_unsent(&claim.ticket, error),
        };
        let Claim {
            ticket,
            request,
            input,
            images,
            ..
        } = claim;
        if let Err(error) = runtime.check_cancelled() {
            session.close()?;
            return self.release_unsent(&ticket, error);
        }
        if let Err(error) = self.bind(&ticket, session.id()) {
            session.close()?;
            self.cancel_open(&ticket)?;
            return Err(error.into());
        }
        let response = session.run(&input).map(|text| (text, session.take_parts()));
        // A failed close or ambiguous send must leave the sent receipt pending.
        session.close()?;
        let (output, parts) = match response {
            Ok(output) => output,
            Err(error) => {
                if error.is_cancelled() {
                    self.confirm_cancel(&ticket)?;
                }
                return Err(error);
            }
        };
        self.complete_with_parts(&ticket, &output, &parts)?;
        let (audio, images) = images
            .iter()
            .map(|i| i.info().clone())
            .partition(crate::ImageRef::is_audio);
        Ok(Turn {
            images,
            audio,
            request,
            input,
            output,
        })
    }
}
