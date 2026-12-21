//! Each runtime provides a stable profile and a per-call cancellation signal.
use crate::Error;

/// Only report cancellation when dispatch did not occur or termination was confirmed.
pub trait RuntimeError: From<Error> {
    fn is_cancelled(&self) -> bool;
}

pub trait Runtime {
    type Error: RuntimeError;
    type Session: Session<Error = Self::Error>;

    /// Stable, non-sensitive identity for the engine, account and thread storage.
    fn profile(&self) -> &str;
    fn check_cancelled(&self) -> Result<(), Self::Error>;
    /// Restore exactly the specified native thread, or fail before sending any prompt.
    fn open_turn(&self, claim: &crate::Claim) -> Result<Self::Session, Self::Error> {
        if !claim.images.is_empty() {
            return Err(Error::Invalid.into());
        }
        self.open(claim.resume.as_deref())
    }
    fn open(&self, resume: Option<&str>) -> Result<Self::Session, Self::Error>;
}

pub trait Session {
    type Error: RuntimeError;
    fn id(&self) -> &str;
    /// Return success only for complete replies. Never retry an uncertain send.
    fn run(&mut self, input: &str) -> Result<String, Self::Error>;
    /// Collected only on a successful run. The receipt still requires a successful close.
    fn take_parts(&mut self) -> crate::TurnParts {
        crate::TurnParts::default()
    }
    fn close(self) -> Result<(), Self::Error>;
}
