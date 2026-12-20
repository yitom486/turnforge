#![cfg(all(feature = "acp-runtime", feature = "sqlite"))]
use std::{fs, time::Duration};
use turnforge::{
    Channel, Error, Harness, Key,
    acp::{AcpEngineConfig, AcpError, CancellationToken},
};

mod fixtures;
use fixtures::config;

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn resume_real_sidecar_and_reject_incomplete_turns() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let cancel = CancellationToken::default();
    let path = dir.path().join("ledger.sqlite");
    let topic = Key::new("a", "b", Channel::Topic, "en/reading");
    let main = Key::new("a", "b", Channel::Main, "default");
    let mut h = Harness::open(&path).unwrap();
    assert_eq!(
        h.ask_acp(&topic, "local", "1", "one", &cfg, &cancel)
            .unwrap(),
        "one"
    );
    drop(h);
    let mut h = Harness::open(&path).unwrap();
    assert_eq!(
        h.ask_acp(&topic, "local", "2", "two", &cfg, &cancel)
            .unwrap(),
        "one|two"
    );
    assert_eq!(
        h.ask_acp(&topic, "local", "2", "two", &cfg, &cancel)
            .unwrap(),
        "one|two"
    );
    assert_eq!(
        h.ask_acp(&main, "local", "1", "main", &cfg, &cancel)
            .unwrap(),
        "main"
    );
    assert!(matches!(
        h.ask_acp(&main, "local", "2", "truncate", &cfg, &cancel),
        Err(AcpError::Incomplete(_))
    ));
    assert!(h.pending(&main).unwrap().unwrap().dispatched);
    assert_eq!(h.history(&main).unwrap().len(), 1);
    assert!(matches!(
        h.ask_acp(&main, "local", "2", "truncate", &cfg, &cancel),
        Err(AcpError::Ledger(Error::Pending))
    ));
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(calls.matches("session/prompt").count(), 4);
    assert_eq!(calls.matches("session/new").count(), 2);
    assert_eq!(calls.matches("session/load").count(), 2);
    assert!(!calls.contains("session/delete"));
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn missing_agent_memory_never_starts_a_replacement_thread() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let key = Key::new("a", "b", Channel::Topic, "x");
    let mut db = Harness::open(":memory:").unwrap();
    let token = CancellationToken::default();
    db.ask_acp(&key, "local", "1", "one", &cfg, &token).unwrap();
    let original = dir
        .path()
        .join(fs::read_to_string(dir.path().join("latest")).unwrap());
    let backup = dir.path().join("disabled");
    fs::rename(&original, &backup).unwrap();
    assert!(db.ask_acp(&key, "local", "2", "two", &cfg, &token).is_err());
    assert!(db.pending(&key).unwrap().is_none());
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(calls.matches("session/new").count(), 1);
    assert_eq!(calls.matches("session/prompt").count(), 1);
    fs::rename(backup, original).unwrap();
    assert_eq!(
        db.ask_acp(&key, "local", "2", "two", &cfg, &token).unwrap(),
        "one|two"
    );
}

#[test]
fn pre_cancel_or_open_failure_releases_the_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let key = Key::new("a", "b", Channel::Main, "m");
    let mut db = Harness::open(":memory:").unwrap();
    let mut cfg = AcpEngineConfig::new(dir.path());
    cfg.program = dir.path().join("missing-program");
    cfg.engine_runtime = "custom".into();
    let token = CancellationToken::default();
    token.cancel();
    assert!(matches!(
        db.ask_acp(&key, "local", "1", "text", &cfg, &token),
        Err(AcpError::Cancelled)
    ));
    assert!(db.pending(&key).unwrap().is_none());
    assert!(matches!(
        db.ask_acp(
            &key,
            "local",
            "1",
            "text",
            &cfg,
            &CancellationToken::default()
        ),
        Err(AcpError::Engine(_))
    ));
    assert!(db.pending(&key).unwrap().is_none());
}

fn cancel_while_running(input: &str, queued: bool) -> (Harness, Key, Result<String, AcpError>) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let key = Key::new("a", "b", Channel::Topic, "cancel");
    let mut db = Harness::open(":memory:").unwrap();
    let token = CancellationToken::default();
    let signal = token.clone();
    let ready = dir.path().join("waiting");
    let worker = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while !ready.exists() {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "agent never received prompt"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        signal.cancel();
    });
    let result = if queued {
        db.enqueue_acp(&key, "local", "1", input, &cfg).unwrap();
        db.enqueue_acp(&key, "local", "2", "next", &cfg).unwrap();
        db.run_next_acp(&key, "local", &cfg, &token)
            .map(|turn| turn.unwrap().output)
    } else {
        db.ask_acp(&key, "local", "1", input, &cfg, &token)
    };
    worker.join().unwrap();
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert_eq!(
        calls.matches("session/cancel").count(),
        1,
        "{calls} {result:?}"
    );
    assert!(db.history(&key).unwrap().is_empty());
    if queued {
        assert_eq!(
            db.status(&key, "1").unwrap(),
            Some(turnforge::State::Cancelled)
        );
        let next = db
            .run_next_acp(&key, "local", &cfg, &CancellationToken::default())
            .unwrap()
            .unwrap();
        assert_eq!(next.output, "next");
        assert_eq!(db.history(&key).unwrap().len(), 1);
    }
    (db, key, result)
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn confirmed_cancellation_unlocks_the_conversation() {
    let (db, key, result) = cancel_while_running("wait", false);
    assert!(db.pending(&key).unwrap().is_none(), "{result:?}");
    assert!(matches!(result, Err(AcpError::Cancelled)));
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn unconfirmed_cancellation_stays_pending() {
    let (db, key, result) = cancel_while_running("late", false);
    assert!(db.pending(&key).unwrap().unwrap().dispatched);
    assert!(matches!(result, Err(AcpError::Engine(_))));
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn durable_acp_retries_open_failure_and_resumes_without_repeating_prompts() {
    use turnforge::State;
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let token = CancellationToken::default();
    let key = Key::new("a", "b", Channel::Topic, "queue");
    let path = dir.path().join("ledger.sqlite");
    let mut db = Harness::open(&path).unwrap();
    db.enqueue_acp(&key, "local", "1", "one", &cfg).unwrap();
    db.enqueue_acp(&key, "local", "2", "two", &cfg).unwrap();
    let mut bad = cfg.clone();
    bad.program = dir.path().join("missing");
    assert!(db.run_next_acp(&key, "local", &bad, &token).is_err());
    assert_eq!(db.status(&key, "1").unwrap(), Some(State::Queued));
    let one = db
        .run_next_acp(&key, "local", &cfg, &token)
        .unwrap()
        .unwrap();
    assert_eq!(one.output, "one");
    drop(db);
    let mut db = Harness::open(&path).unwrap();
    assert_eq!(
        db.enqueue_acp(&key, "local", "1", "one", &cfg).unwrap(),
        State::Done {
            output: "one".into()
        }
    );
    let two = db
        .run_next_acp(&key, "local", &cfg, &token)
        .unwrap()
        .unwrap();
    assert_eq!(two.request, "2");
    assert_eq!(two.output, "one|two");
    assert!(
        db.run_next_acp(&key, "local", &cfg, &token)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("calls"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        2
    );
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn next_task_can_resume_the_same_thread_after_cancellation() {
    let (_, _, result) = cancel_while_running("wait", true);
    assert!(matches!(result, Err(AcpError::Cancelled)));
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn shared_and_isolated_routes_share_receipts_but_never_share_owners() {
    use turnforge::acp::SharedAcp;
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let path = dir.path().join("db.sqlite");
    let main = Key::new("org", "alice", Channel::Main, "default");
    let other = Key::new("org", "bob", Channel::Main, "default");
    let topic = Key::new("org", "alice", Channel::Topic, "reading");
    let cancel = CancellationToken::default();
    let mut db = Harness::open(&path).unwrap();
    let open = || SharedAcp::new(&path, "org", "alice", "local", cfg.clone()).unwrap();
    let shared = open();
    let count = || {
        fs::read_to_string(dir.path().join("processes"))
            .unwrap()
            .lines()
            .count()
    };
    assert!(matches!(
        shared.ask(&other, "1", "secret", &cancel),
        Err(AcpError::Ledger(Error::Denied))
    ));
    assert!(matches!(
        shared.enqueue(&other, "1", "secret"),
        Err(Error::Denied)
    ));
    assert!(matches!(
        shared.run_next(&other, &cancel),
        Err(AcpError::Ledger(Error::Denied))
    ));
    shared.enqueue(&main, "1", "first").unwrap();
    assert!(!dir.path().join("processes").exists());
    assert_eq!(
        shared.run_next(&main, &cancel).unwrap().unwrap().output,
        "first"
    );
    assert_eq!(shared.ask(&topic, "1", "topic", &cancel).unwrap(), "topic");
    assert_eq!(
        shared.ask(&main, "2", "next", &cancel).unwrap(),
        "first|next"
    );
    assert_eq!(count(), 1);
    drop(shared);
    assert_eq!(
        db.ask_acp(&main, "local", "2", "next", &cfg, &cancel)
            .unwrap(),
        "first|next"
    );
    let replacement = open();
    assert_eq!(
        replacement.ask(&main, "2", "next", &cancel).unwrap(),
        "first|next"
    );
    assert_eq!(count(), 1);
    assert_eq!(
        replacement.ask(&main, "3", "again", &cancel).unwrap(),
        "first|next|again"
    );
    assert_eq!(count(), 2);
    assert_eq!(db.history(&main).unwrap().len(), 3);
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn workflow_deadline_cancels_acp_and_waits_for_cleanup() {
    use turnforge::{Step, WorkflowPolicy};
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path());
    let path = root.path().join("db");
    let key = Key::new("app", "owner", Channel::Topic, "slow");
    let mut db = Harness::open(&path).unwrap();
    let policy = WorkflowPolicy {
        max_steps: 1,
        max_attempts: 2,
        max_dispatches: 2,
        timeout_ms: 2000,
        backoff_ms: 5,
        max_backoff_ms: 50,
        tokens: None,
        cost_micros: None,
    };
    db.start_workflow_with_policy(
        &key,
        "run",
        &[Step {
            id: "wait".into(),
            input: "wait".into(),
        }],
        policy,
    )
    .unwrap();
    let result = db.run_controlled(&key, "run", 1, |step, effect, attempt| {
        let mut worker = Harness::open(&path)?;
        match worker.ask_acp(&key, "local", effect, &step.input, &cfg, &attempt.cancel) {
            Err(AcpError::Cancelled) => Err(Error::Cancelled),
            other => panic!("expected ACP cancellation, got {other:?}"),
        }
    });
    assert!(matches!(result, Err(Error::Timeout)));
    let calls = fs::read_to_string(root.path().join("calls")).unwrap();
    assert_eq!(calls.matches("session/prompt").count(), 1);
    assert_eq!(calls.matches("session/cancel").count(), 1);
    assert!(db.pending(&key).unwrap().is_none());
    // Cancelling a prompt does not prove absence of tool effects.
    assert!(db.pending_step(&key, "run").unwrap().unwrap().dispatched);
    assert!(matches!(db.claim_step(&key, "run"), Err(Error::Pending)));
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn engine_usage_is_redacted_and_never_counted_again_on_replay() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let mut db = Harness::open(":memory:").unwrap();
    let key = Key::new(
        "private-work",
        "private-user",
        Channel::Topic,
        "private-session",
    );
    let token = CancellationToken::default();
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = output.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..2 {
            assert_eq!(
                db.ask_acp(
                    &key,
                    "local",
                    "private-request",
                    "probe-usage",
                    &cfg,
                    &token
                )
                .unwrap(),
                "private-reply"
            );
        }
        db.ask_acp(&key, "local", "other", "no-usage", &cfg, &token)
            .unwrap();
    });
    let log = fs::read_to_string(output.path()).unwrap();
    assert!(!log.contains("private-") && !log.contains("probe-usage"));
    assert_eq!(log.matches("input_tokens=17").count(), 1, "{log}");
    assert!(log.contains("output_tokens=6"), "{log}");
    assert!(log.contains("cached_read_tokens=0"), "{log}");
    assert!(!log.contains("cached_write_tokens="), "{log}");
}

#[test]
#[ignore = "requires Node and the published ACP sidecar, see README"]
fn code_mode_is_negotiated_by_the_engine_per_session() {
    for (capability, requested, expected) in [
        ("ptc", true, "ptc"),
        ("ptc", false, "native"),
        ("none", true, "native"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.custom_args.push(capability.into());
        cfg.code_mode = Some(requested);
        let key = Key::new("app", "user", Channel::Topic, "thread");
        let mut db = Harness::open(":memory:").unwrap();
        let token = CancellationToken::default();
        assert_eq!(
            db.ask_acp(&key, "test", "1", "hello", &cfg, &token)
                .unwrap(),
            "hello"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("mode")).unwrap(),
            expected
        );
    }
}
