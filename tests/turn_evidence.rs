#![cfg(feature = "sqlite")]
use turnforge::{
    Channel, DispatchStage, Error, Harness, Key, Start, State, Ticket, TurnEvidence, TurnOutcome,
};

fn submitted(h: &mut Harness, k: &Key, req: &str) -> Ticket {
    let Start::Ready { ticket, .. } = h.begin(k, "agent/account", req, "private prompt").unwrap()
    else {
        panic!("unexpected replay")
    };
    h.bind(&ticket, "thread").unwrap();
    ticket
}

fn evidence(outcome: TurnOutcome) -> TurnEvidence {
    TurnEvidence {
        delivery: if outcome == TurnOutcome::NotSent {
            DispatchStage::NotSent
        } else {
            DispatchStage::Written
        },
        accepted: matches!(outcome, TurnOutcome::Completed | TurnOutcome::Failed),
        running: outcome == TurnOutcome::Completed,
        queued: outcome == TurnOutcome::Unknown,
        outcome,
    }
}

#[test]
fn final_observations_reopen_without_ambiguous_retries() {
    use TurnOutcome::*;
    for (outcome, output, phase) in [
        (
            Completed,
            Some("private response"),
            State::Done {
                output: "private response".into(),
            },
        ),
        (Completed, None, State::Sent),
        (Cancelled, None, State::Cancelled),
        (CancelUnconfirmed, None, State::Sent),
        (Unknown, None, State::Sent),
        (Failed, None, State::Abandoned),
        (NotSent, None, State::Abandoned),
        (Rejected, None, State::Abandoned),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let k = Key::new("space", "user", Channel::Topic, "topic");
        let mut h = Harness::open(&db).unwrap();
        let t = submitted(&mut h, &k, "same");
        assert_eq!(h.turn_evidence(&k, "agent/account", "same").unwrap(), None);
        h.settle_turn(&t, evidence(outcome), output).unwrap();
        drop(h);
        let mut h = Harness::open(&db).unwrap();
        assert_eq!(
            h.turn_evidence(&k, "agent/account", "same").unwrap(),
            Some(evidence(outcome))
        );
        assert_eq!(h.status(&k, "same").unwrap().as_ref(), Some(&phase));
        assert!(matches!(
            h.settle_turn(&t, evidence(Cancelled), None),
            Err(Error::Stale)
        ));
        assert!(matches!(
            h.turn_evidence(&k, "wrong", "same"),
            Err(Error::RuntimeMismatch)
        ));
        let other = Key::new("space", "other", Channel::Topic, "topic");
        assert_eq!(
            h.turn_evidence(&other, "agent/account", "same").unwrap(),
            None
        );
        let same = h.begin(&k, "agent/account", "same", "private prompt");
        assert!(!matches!(same, Ok(Start::Ready { .. })));
        let next = h.begin(&k, "agent/account", "new", "next");
        if phase == State::Sent {
            assert!(matches!(same, Err(Error::Pending)));
            assert!(matches!(next, Err(Error::Pending)));
        } else {
            assert!(matches!(next, Ok(Start::Ready { .. })));
        }
        let conn = rusqlite::Connection::open(db).unwrap();
        let raw: String = conn
            .query_row("SELECT evidence FROM turn_execution", [], |r| r.get(0))
            .unwrap();
        assert!(!raw.contains("private") && !raw.contains("thread"));
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            11
        );
    }
}

#[test]
fn failed_commit_rolls_back_evidence_and_legacy_receipt_together() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let k = Key::new("space", "user", Channel::Topic, "topic");
    let mut h = Harness::open(&db).unwrap();
    let old = submitted(&mut h, &k, "old");
    h.complete(&old, "legacy").unwrap();
    let t = submitted(&mut h, &k, "new");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_commit BEFORE UPDATE ON turns BEGIN SELECT RAISE(ABORT,'failure'); END;").unwrap();
    assert!(matches!(
        h.settle_turn(&t, evidence(TurnOutcome::Completed), Some("new")),
        Err(Error::Storage(_))
    ));
    assert_eq!(h.status(&k, "new").unwrap(), Some(State::Sent));
    assert_eq!(h.turn_evidence(&k, "agent/account", "new").unwrap(), None);
    conn.execute_batch("DROP TRIGGER fail_commit").unwrap();
    h.settle_turn(&t, evidence(TurnOutcome::Completed), Some("new"))
        .unwrap();
    assert_eq!(h.turn_evidence(&k, "agent/account", "old").unwrap(), None);
    assert!(
        matches!(h.begin(&k,"agent/account","old","private prompt"),Ok(Start::Replay{output}) if output=="legacy")
    );
}

#[test]
fn contradictory_evidence_cannot_close_a_bound_ticket() {
    let mut h = Harness::open(":memory:").unwrap();
    let k = Key::new("space", "user", Channel::Topic, "topic");
    let t = submitted(&mut h, &k, "first");
    for (mut e, output) in [
        (evidence(TurnOutcome::NotSent), None),
        (evidence(TurnOutcome::Completed), Some(" ")),
        (evidence(TurnOutcome::Unknown), Some("partial")),
        (evidence(TurnOutcome::Rejected), None),
    ] {
        e.queued = true;
        assert!(matches!(h.settle_turn(&t, e, output), Err(Error::Invalid)));
    }
    assert_eq!(h.status(&k, "first").unwrap(), Some(State::Sent));
    assert_eq!(h.turn_evidence(&k, "agent/account", "first").unwrap(), None);
}

#[test]
fn telemetry_distinguishes_engine_evidence_and_last_call() {
    let out = tempfile::NamedTempFile::new().unwrap();
    let file = out.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        evidence(TurnOutcome::Unknown).record(std::time::Duration::from_millis(42));
        turnforge::UsageSnapshot {
            total_tokens: Some(10),
            reasoning_tokens: Some(2),
            ..Default::default()
        }
        .record(turnforge::UsageScope::LastCall);
    });
    let log = std::fs::read_to_string(out.path()).unwrap();
    for field in [
        "outcome=Unknown",
        "delivery=Written",
        "queued=true",
        "elapsed_ms=42",
        "scope=\"last_call\"",
        "reasoning_tokens=2",
        "total_tokens=10",
    ] {
        assert!(log.contains(field), "{log}");
    }
    assert!(!log.contains("scope=\"turn\""));
}

#[test]
fn native_checkpoint_is_scoped_immutable_and_removed_by_legacy_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let k = Key::new("space", "owner", Channel::Topic, "one");
    let mut h = Harness::open(&db).unwrap();
    let t = submitted(&mut h, &k, "r");
    let conn = rusqlite::Connection::open(&db).unwrap();
    assert!(
        h.pending_native_turn(&k, "agent/account", "r")
            .unwrap()
            .is_none()
    );
    assert!(!conn.table_exists(None, "pending_native_turn").unwrap());
    h.checkpoint_turn(&t, "native").unwrap();
    h.checkpoint_turn(&t, "native").unwrap();
    assert!(matches!(
        h.checkpoint_turn(&t, "changed"),
        Err(Error::Stale)
    ));
    h.settle_turn(&t, evidence(TurnOutcome::Unknown), None)
        .unwrap();
    drop(h);
    let mut h = Harness::open(&db).unwrap();
    let pair = h
        .pending_native_turn(&k, "agent/account", "r")
        .unwrap()
        .unwrap();
    assert_eq!(
        (pair.thread.as_str(), pair.turn_id.as_str()),
        ("thread", "native")
    );
    assert!(matches!(
        h.pending_native_turn(&k, "other", "r"),
        Err(Error::RuntimeMismatch)
    ));
    let other = Key::new("space", "different", Channel::Topic, "one");
    assert!(
        h.pending_native_turn(&other, "agent/account", "r")
            .unwrap()
            .is_none()
    );
    h.abandon(&t).unwrap();
    assert!(matches!(h.checkpoint_turn(&t, "native"), Err(Error::Stale)));
    assert_eq!(
        conn.query_row("SELECT count(*) FROM pending_native_turn", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    let t = submitted(&mut h, &k, "r2");
    h.checkpoint_turn(&t, "next").unwrap();
    h.settle_turn(&t, evidence(TurnOutcome::Completed), Some("ok"))
        .unwrap();
    assert!(
        h.pending_native_turn(&k, "agent/account", "r2")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        11
    );
}

#[test]
fn pending_inventory_is_scoped_read_only_and_compatible_with_legacy_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let mut h = Harness::open(&db).unwrap();
    let key = |name| Key::new("space", "user", Channel::Topic, name);
    let list = |h: &Harness| {
        h.pending_turns("space", "user", Channel::Topic, "agent/account")
            .unwrap()
    };
    let t = submitted(&mut h, &key("old"), "same");
    let old = list(&h);
    assert_eq!(old.len(), 1);
    assert!(old[0].dispatched && !old[0].has_checkpoint && old[0].evidence.is_none());
    let conn = rusqlite::Connection::open(&db).unwrap();
    assert!(!conn.table_exists(None, "turn_execution").unwrap());
    assert!(!conn.table_exists(None, "pending_native_turn").unwrap());
    for k in [
        Key::new("other", "user", Channel::Topic, "other"),
        Key::new("space", "other", Channel::Topic, "other"),
        Key::new("space", "user", Channel::Main, "other"),
    ] {
        h.begin(&k, "agent/account", "same", "private").unwrap();
    }
    h.begin(&key("other"), "other-profile", "same", "private")
        .unwrap();
    h.enqueue(&key("queued"), "agent/account", "same", "private")
        .unwrap();
    h.begin(&key("opening"), "agent/account", "same", "private")
        .unwrap();
    let Start::Ready { ticket: lost, .. } = h
        .begin(&key("lost"), "agent/account", "same", "private")
        .unwrap()
    else {
        panic!()
    };
    h.bind(&lost, "another-thread").unwrap();
    h.checkpoint_turn(&lost, "private-id").unwrap();
    h.settle_turn(&lost, evidence(TurnOutcome::CancelUnconfirmed), None)
        .unwrap();
    h.complete(&t, "private reply").unwrap();
    drop(h);
    let mut h = Harness::open(&db).unwrap();
    let rows = list(&h);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "opening");
    assert!(!rows[0].dispatched);
    assert_eq!(rows[1].name, "lost");
    assert!(rows[1].dispatched && rows[1].has_checkpoint);
    assert_eq!(
        rows[1].evidence,
        Some(evidence(TurnOutcome::CancelUnconfirmed))
    );
    assert!(!format!("{rows:?}").contains("private"));
    assert!(matches!(
        h.begin(&key("lost"), "agent/account", "next", "next"),
        Err(Error::Pending)
    ));
    h.confirm_cancel(&lost).unwrap();
    assert_eq!(list(&h), rows[..1]);
}
