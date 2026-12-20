//! Exercise dispatch with a host-owned store. Only the optional bridge test needs Node.
use std::cell::RefCell;
use std::rc::Rc;
use turnforge::{
    Channel, Error, Harness, Key, Result, Start, Ticket,
    ports::{ExecutionStore, Runtime, RuntimeError, Session},
};

#[cfg(feature = "acp-runtime")]
mod fixtures;

const EXISTING: &str = "00000000-0000-4000-8000-000000000001";

type Log = Rc<RefCell<Vec<&'static str>>>;

struct Store(Log);
impl ExecutionStore for Store {
    fn begin(
        &mut self,
        _: &Key,
        _: &str,
        request: &str,
        _: &str,
        _: &[turnforge::Image],
    ) -> Result<Start> {
        self.0.borrow_mut().push("reserve");
        if request == "cached" {
            return Ok(Start::Replay {
                output: "cached answer".into(),
            });
        }
        Ok(Start::Ready {
            ticket: Ticket::from_token("token".into()),
            resume: Some(EXISTING.into()),
        })
    }

    fn bind(&mut self, _: &Ticket, id: &str) -> Result<()> {
        if id != EXISTING {
            return Err(Error::ThreadMismatch);
        }
        self.0.borrow_mut().push("bind");
        Ok(())
    }

    fn complete(&mut self, _: &Ticket, _: &str) -> Result<()> {
        self.0.borrow_mut().push("commit");
        Ok(())
    }

    fn cancel_open(&mut self, _: &Ticket) -> Result<()> {
        self.0.borrow_mut().push("release");
        Ok(())
    }

    fn confirm_cancel(&mut self, _: &Ticket) -> Result<()> {
        self.0.borrow_mut().push("cancel");
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Failure {
    Storage,
    Open,
    WrongThread,
    Disconnected,
    Cancelled,
    Close,
}

impl From<Error> for Failure {
    fn from(_: Error) -> Self {
        Self::Storage
    }
}

impl RuntimeError for Failure {
    fn is_cancelled(&self) -> bool {
        *self == Self::Cancelled
    }
}

#[derive(Clone)]
struct Engine(Log, Option<Failure>);
impl Runtime for Engine {
    type Error = Failure;
    type Session = Self;
    fn profile(&self) -> &str {
        "test"
    }

    fn check_cancelled(&self) -> std::result::Result<(), Failure> {
        Ok(())
    }

    fn open(&self, resume: Option<&str>) -> std::result::Result<Self, Failure> {
        self.0.borrow_mut().push("open");
        assert_eq!(resume, Some(EXISTING));
        if self.1 == Some(Failure::Open) {
            return Err(Failure::Open);
        }
        Ok(self.clone())
    }
}

impl Session for Engine {
    type Error = Failure;
    fn id(&self) -> &str {
        if self.1 == Some(Failure::WrongThread) {
            "wrong"
        } else {
            EXISTING
        }
    }

    fn run(&mut self, input: &str) -> std::result::Result<String, Failure> {
        assert_eq!(input, "question");
        self.0.borrow_mut().push("send");
        if self.1.is_none() {
            turnforge::UsageSnapshot {
                input_tokens: Some(17),
                cached_read_tokens: Some(0),
                output_tokens: Some(-9),
                cost_usd: Some(f64::NAN),
                ..Default::default()
            }
            .record(turnforge::UsageScope::Turn);
        }
        match self.1 {
            Some(e @ (Failure::Disconnected | Failure::Cancelled)) => Err(e),
            _ => Ok("answer".into()),
        }
    }

    fn close(self) -> std::result::Result<(), Failure> {
        self.0.borrow_mut().push("close");
        if self.1 == Some(Failure::Close) {
            return Err(Failure::Close);
        }
        Ok(())
    }
}

#[test]
fn execution_order_is_independent_of_storage_and_transport() {
    let key = Key::new("app", "p", Channel::Main, "default");
    for (failure, expected) in [
        (None, "reserve open bind send close commit"),
        (Some(Failure::Open), "reserve open release"),
        (Some(Failure::WrongThread), "reserve open close release"),
        (Some(Failure::Disconnected), "reserve open bind send close"),
        (
            Some(Failure::Cancelled),
            "reserve open bind send close cancel",
        ),
        (Some(Failure::Close), "reserve open bind send close"),
    ] {
        let log = Log::default();
        let mut app = Harness::with_store(Store(log.clone()));
        let engine = Engine(log.clone(), failure);
        let answer = app.ask(&key, "request", "question", &engine);
        match failure {
            None => assert_eq!(answer.unwrap(), "answer"),
            Some(Failure::WrongThread) => assert_eq!(answer.unwrap_err(), Failure::Storage),
            Some(error) => assert_eq!(answer.unwrap_err(), error),
        }
        assert_eq!(log.borrow().join(" "), expected);
        log.borrow_mut().clear();
        assert_eq!(
            app.ask(&key, "cached", "question", &engine).unwrap(),
            "cached answer"
        );
        assert_eq!(*log.borrow(), ["reserve"]);
        assert!(app.run_next(&key, &engine).unwrap().is_none());
        assert_eq!(*log.borrow(), ["reserve"]);
    }
}

#[test]
fn invalid_requests_do_not_reach_adapters() {
    let key = Key::new("app", "p", Channel::Main, "default");
    let log = Log::default();
    let mut app = Harness::with_store(Store(log.clone()));
    let engine = Engine(log.clone(), None);
    assert!(matches!(
        app.begin(&key, "test", "", "question"),
        Err(Error::Invalid)
    ));
    assert!(app.ask(&key, "request", " ", &engine).is_err());
    assert!(log.borrow().is_empty());
}

#[cfg(feature = "sqlite")]
#[test]
fn reopening_blocks_ambiguous_sends_until_reconciliation() {
    use turnforge::State;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("ledger.db");
    let key = Key::new("app", "p", Channel::Topic, "reading");
    let log = Log::default();
    let mut app = Harness::open(&path).unwrap();
    let Start::Ready { ticket, .. } = app.begin(&key, "test", "seed", "first").unwrap() else {
        panic!("new conversation")
    };
    app.bind(&ticket, EXISTING).unwrap();
    app.complete(&ticket, "first reply").unwrap();
    for request in ["a", "b"] {
        app.enqueue(&key, "test", request, "question").unwrap();
    }
    let disconnected = Engine(log.clone(), Some(Failure::Disconnected));
    assert_eq!(
        app.run_next(&key, &disconnected).unwrap_err(),
        Failure::Disconnected
    );
    drop(app);

    let mut app = Harness::open(&path).unwrap();
    let engine = Engine(log.clone(), None);
    assert_eq!(app.status(&key, "a").unwrap(), Some(State::Sent));
    assert_eq!(app.status(&key, "b").unwrap(), Some(State::Queued));
    assert!(matches!(app.claim_next(&key, "test"), Err(Error::Pending)));
    assert!(app.ask(&key, "a", "question", &engine).is_err());
    assert!(app.run_next(&key, &engine).is_err());
    assert_eq!(*log.borrow(), ["open", "send", "close"]);

    // The host has recovered the original response from the remote system.
    let pending = app.pending(&key).unwrap().unwrap();
    app.complete(&pending.ticket, "recovered").unwrap();
    assert_eq!(
        app.ask(&key, "a", "question", &engine).unwrap(),
        "recovered"
    );
    assert_eq!(app.run_next(&key, &engine).unwrap().unwrap().request, "b");
    assert_eq!(
        *log.borrow(),
        ["open", "send", "close", "open", "send", "close"]
    );
}

#[cfg(feature = "acp-runtime")]
#[test]
fn acp_replay_empty_queue_and_precancel_do_not_launch_an_engine() {
    use turnforge::acp::{AcpEngineConfig, AcpError, CancellationToken};
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AcpEngineConfig::new(dir.path());
    cfg.program = dir.path().join("absent-engine");
    let cancel = CancellationToken::default();
    let key = Key::new("app", "p", Channel::Main, "default");
    let log = Log::default();
    let mut app = Harness::with_store(Store(log.clone()));
    assert_eq!(
        app.ask_acp(&key, "local", "cached", "question", &cfg, &cancel)
            .unwrap(),
        "cached answer"
    );
    assert!(
        app.run_next_acp(&key, "local", &cfg, &cancel)
            .unwrap()
            .is_none()
    );
    cancel.cancel();
    assert!(matches!(
        app.ask_acp(&key, "local", "new", "question", &cfg, &cancel),
        Err(AcpError::Cancelled)
    ));
    assert_eq!(*log.borrow(), ["reserve"]);
}

#[cfg(feature = "acp-runtime")]
#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn acp_restores_the_host_session_without_builtin_storage() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let cfg = fixtures::config(dir.path());
    fs::write(dir.path().join(EXISTING), r#"["previous"]"#).unwrap();
    let key = Key::new("app", "p", Channel::Main, "default");
    let log = Log::default();
    let mut app = Harness::with_store(Store(log.clone()));
    let cancel = turnforge::CancellationToken::default();
    assert_eq!(
        app.ask_acp(&key, "local", "new", "question", &cfg, &cancel)
            .unwrap(),
        "previous|question"
    );
    assert_eq!(*log.borrow(), ["reserve", "bind", "commit"]);
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.lines().any(|method| method == "session/load"));
    assert!(!calls.lines().any(|method| method == "session/new"));
    assert_eq!(
        calls
            .lines()
            .filter(|method| *method == "session/prompt")
            .count(),
        1
    );
}

#[cfg(feature = "acp-runtime")]
#[test]
fn direct_scope_and_cancel_are_checked_before_launch() {
    use turnforge::acp::{
        AcpEngineConfig, AcpError, CancellationToken, Prompt, SessionRef, run_acp,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AcpEngineConfig::new(dir.path());
    cfg.program = dir.path().join("absent-engine");
    cfg.engine_runtime = "custom".into();
    let cancel = CancellationToken::default();
    let key = Key::new("app", "p", Channel::Main, "default");
    let mut saved = SessionRef {
        key: key.clone(),
        profile: "other".into(),
        engine_runtime: "custom".into(),
        session_id: EXISTING.into(),
    };
    let run = |reference: &SessionRef| {
        run_acp(
            &key,
            "local",
            "req",
            Prompt {
                text: "hello",
                images: &[],
            },
            Some(reference),
            &cfg,
            (&cancel).into(),
        )
    };
    assert!(matches!(
        run(&saved),
        Err(AcpError::Ledger(Error::RuntimeMismatch))
    ));
    saved.profile = "local".into();
    saved.engine_runtime = "pi-native".into();
    assert!(matches!(
        run(&saved),
        Err(AcpError::Ledger(Error::RuntimeMismatch))
    ));
    saved.engine_runtime = "custom".into();
    saved.key = Key::new("app", "other", Channel::Main, "default");
    assert!(matches!(
        run(&saved),
        Err(AcpError::Ledger(Error::ThreadMismatch))
    ));
    saved.key = key.clone();
    saved.session_id.clear();
    assert!(matches!(run(&saved), Err(AcpError::Ledger(Error::Invalid))));
    saved.session_id = EXISTING.into();
    let mut conflicting = cfg.clone();
    conflicting.resume_session_id = Some(EXISTING.into());
    let error = run_acp(
        &key,
        "local",
        "req",
        Prompt {
            text: "hello",
            images: &[],
        },
        None,
        &conflicting,
        (&cancel).into(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("scoped resume"));
    cancel.cancel();
    assert!(matches!(run(&saved), Err(AcpError::Cancelled)));
}

#[cfg(feature = "acp-runtime")]
#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn direct_restores_exactly_once_and_never_retries_incomplete_turns() {
    use turnforge::acp::{AcpError, CancellationToken, Prompt, SessionRef, run_acp};
    let dir = tempfile::tempdir().unwrap();
    let cfg = fixtures::config(dir.path());
    let cancel = CancellationToken::default();
    let key = Key::new("app", "p", Channel::Main, "default");
    let run = |text: &str, resume: Option<&SessionRef>| {
        run_acp(
            &key,
            "local",
            text,
            Prompt { text, images: &[] },
            resume,
            &cfg,
            (&cancel).into(),
        )
    };
    let first = run("one", None).unwrap();
    assert_eq!(first.output, "one");
    assert!(first.usage.is_none());
    let mut saved = first.session;
    let next = run("two", Some(&saved)).unwrap();
    assert_eq!(next.output, "one|two");
    assert_eq!(next.session.session_id, saved.session_id);
    assert!(matches!(
        run("truncate", Some(&saved)),
        Err(AcpError::Incomplete(_))
    ));
    saved.session_id = EXISTING.into();
    assert!(run("never sent", Some(&saved)).is_err());
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    let count = |method| calls.lines().filter(|m| *m == method).count();
    assert_eq!(count("session/new"), 1);
    assert_eq!(count("session/load"), 3);
    assert_eq!(count("session/prompt"), 3);
}

#[test]
fn native_turns_are_observable_without_a_bridge_or_duplicate_usage() {
    use turnforge::{UsageScope, UsageSnapshot};
    // Other dispatch tests run in parallel without a subscriber.
    let _quiet = tracing::subscriber::set_default(tracing::subscriber::NoSubscriber::default());
    let out = tempfile::NamedTempFile::new().unwrap();
    let file = out.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let mut app = Harness::with_store(Store(Log::default()));
        let key = Key::new(
            "private-work",
            "private-owner",
            Channel::Topic,
            "private-name",
        );
        let engine = Engine(Log::default(), None);
        app.ask(&key, "private-id", "question", &engine).unwrap();
        app.ask(&key, "cached", "private-replay", &engine).unwrap();
        assert!(app.run_next(&key, &engine).unwrap().is_none());
        for error in [Failure::Open, Failure::Cancelled] {
            assert_eq!(
                app.ask(
                    &key,
                    "private-id",
                    "question",
                    &Engine(Log::default(), Some(error))
                ),
                Err(error)
            );
        }
        UsageSnapshot::default().record(UsageScope::Snapshot);
        UsageSnapshot {
            total_tokens: Some(100),
            context_limit: Some(512),
            ..Default::default()
        }
        .record(UsageScope::Session);
    });
    let log = std::fs::read_to_string(out.path()).unwrap();
    for label in ["completed", "replayed", "empty", "error", "cancelled"] {
        let rows = log
            .lines()
            .filter(|line| {
                line.contains("runtime.turn")
                    && line.contains(&format!("outcome=\"{label}\""))
                    && line.contains("elapsed_ms=")
            })
            .count();
        assert_eq!(rows, 1, "{log}");
    }
    let usage = log
        .lines()
        .filter(|line| line.contains("operation=\"usage\""))
        .collect::<Vec<_>>();
    assert_eq!(usage.len(), 2, "{log}");
    assert!(usage[0].contains("runtime.turn") && usage[0].contains("scope=\"turn\""));
    assert!(usage[0].contains("input_tokens=17") && usage[0].contains("cached_read_tokens=0"));
    assert!(usage[1].contains("scope=\"session\"") && usage[1].contains("total_tokens=100"));
    for field in [
        "private-",
        EXISTING,
        "question",
        "answer",
        "output_tokens",
        "cost_usd",
    ] {
        assert!(!log.contains(field), "{log}");
    }
}
