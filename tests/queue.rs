#![cfg(feature = "sqlite")]
use tempfile::tempdir;
use turnforge::{Channel, Error, Harness, Key, State};

fn key() -> Key {
    Key::new("org", "user", Channel::Topic, "docs")
}

#[test]
fn durable_fifo_survives_restart_and_rejects_stale_workers() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    let k = key();
    let mut db = Harness::open(&path).unwrap();
    assert_eq!(db.enqueue(&k, "rt", "a", "one").unwrap(), State::Queued);
    assert_eq!(db.enqueue(&k, "rt", "a", "one").unwrap(), State::Queued);
    assert!(matches!(
        db.enqueue(&k, "rt", "a", "changed"),
        Err(Error::Conflict)
    ));
    db.enqueue(&k, "rt", "b", "two").unwrap();
    assert!(matches!(
        db.begin(&k, "rt", "c", "third"),
        Err(Error::Pending)
    ));
    let old = db.claim_next(&k, "rt").unwrap().unwrap();
    assert_eq!(old.input, "one");
    assert_eq!(db.status(&k, "a").unwrap(), Some(State::Opening));
    drop(db);
    let mut db = Harness::open(&path).unwrap();
    let unfinished = db.unfinished("org", "user", Channel::Topic).unwrap();
    assert_eq!(unfinished.len(), 2);
    assert_eq!(unfinished[0].name, "docs");
    assert_eq!(unfinished[1].request, "b");
    assert_eq!(unfinished[1].state, State::Queued);
    assert!(
        db.unfinished("org", "user", Channel::Main)
            .unwrap()
            .is_empty()
    );
    assert!(
        db.unfinished("org", "other", Channel::Topic)
            .unwrap()
            .is_empty()
    );
    assert!(
        db.unfinished("other", "user", Channel::Topic)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(db.claim_next(&k, "rt"), Err(Error::Pending)));
    db.cancel_open(&db.pending(&k).unwrap().unwrap().ticket)
        .unwrap();
    assert!(matches!(
        db.claim_next(&k, "wrong"),
        Err(Error::RuntimeMismatch)
    ));
    let first = db.claim_next(&k, "rt").unwrap().unwrap();
    assert_eq!(first.request, "a");
    assert_ne!(old.ticket, first.ticket);
    assert!(matches!(db.bind(&old.ticket, "wrong"), Err(Error::Stale)));
    db.bind(&first.ticket, "native").unwrap();
    drop(db);
    let mut db = Harness::open(&path).unwrap();
    assert_eq!(db.status(&k, "a").unwrap(), Some(State::Sent));
    assert!(matches!(db.claim_next(&k, "rt"), Err(Error::Pending)));
    assert!(db.cancel_open(&first.ticket).is_err());
    assert!(db.cancel_queued(&k, "a").is_err());
    db.complete(&first.ticket, "answer").unwrap();
    assert_eq!(
        db.enqueue(&k, "rt", "a", "one").unwrap(),
        State::Done {
            output: "answer".into()
        }
    );
    let second = db.claim_next(&k, "rt").unwrap().unwrap();
    assert_eq!(second.request, "b");
    assert_eq!(second.resume.as_deref(), Some("native"));
    db.bind(&second.ticket, "native").unwrap();
    db.complete(&second.ticket, "answer2").unwrap();
    assert!(db.claim_next(&k, "rt").unwrap().is_none());
    assert!(
        db.unfinished("org", "user", Channel::Topic)
            .unwrap()
            .is_empty()
    );
    assert_eq!(db.history(&k).unwrap().len(), 2);
}

#[test]
fn cancellations_are_terminal_and_scoped() {
    let k = key();
    let mut db = Harness::open(":memory:").unwrap();
    db.enqueue(&k, "rt", "a", "one").unwrap();
    let other = Key::new("org", "other", Channel::Topic, "docs");
    assert!(db.cancel_queued(&other, "a").is_err());
    db.cancel_queued(&k, "a").unwrap();
    assert_eq!(db.enqueue(&k, "rt", "a", "one").unwrap(), State::Cancelled);
    assert!(matches!(
        db.begin(&k, "rt", "a", "one"),
        Err(Error::Cancelled)
    ));
    assert!(db.claim_next(&k, "rt").unwrap().is_none());
    db.enqueue(&k, "rt", "b", "two").unwrap();
    let claim = db.claim_next(&k, "rt").unwrap().unwrap();
    db.bind(&claim.ticket, "thread").unwrap();
    db.confirm_cancel(&claim.ticket).unwrap();
    assert!(db.complete(&claim.ticket, "late").is_err());
    assert_eq!(db.status(&k, "b").unwrap(), Some(State::Cancelled));
    assert!(db.history(&k).unwrap().is_empty());
}

#[test]
fn simultaneous_workers_do_not_claim_twice() {
    use std::sync::{Arc, Barrier};
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    let mut db = Harness::open(&path).unwrap();
    db.enqueue(&key(), "rt", "a", "one").unwrap();
    db.enqueue(&key(), "rt", "b", "two").unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let mut db = Harness::open(&path).unwrap();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                match db.claim_next(&key(), "rt") {
                    Ok(Some(claim)) if claim.request == "a" => 1,
                    Err(Error::Pending) => 0,
                    result => panic!("{result:?}"),
                }
            })
        })
        .collect();
    assert_eq!(
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .sum::<usize>(),
        1
    );
}

#[test]
fn migration_preserves_outputs_and_in_flight_requests() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v1.sqlite");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../src/migrations/001.sql"))
        .unwrap();
    old.execute_batch("
        INSERT INTO sessions VALUES (1,'org','user','topic','docs','rt','original');
        INSERT INTO turns(session,request,input,phase,output) VALUES (1,'1','first','done','answer');
        INSERT INTO turns(session,request,input,phase) VALUES (1,'2','second','sent');
    ").unwrap();
    drop(old);
    let mut db = Harness::open(&path).unwrap();
    let k = key();
    assert_eq!(
        db.status(&k, "1").unwrap(),
        Some(State::Done {
            output: "answer".into()
        })
    );
    assert_eq!(db.status(&k, "2").unwrap(), Some(State::Sent));
    let pending = db.pending(&k).unwrap().unwrap();
    assert_eq!(pending.request, "2");
    db.enqueue(&k, "rt", "3", "third").unwrap();
    assert!(matches!(db.claim_next(&k, "rt"), Err(Error::Pending)));
    db.complete(&pending.ticket, "confirmed").unwrap();
    assert_eq!(
        db.claim_next(&k, "rt").unwrap().unwrap().resume.as_deref(),
        Some("original")
    );
    drop(db);
    let db = Harness::open(&path).unwrap();
    assert_eq!(db.history(&k).unwrap().len(), 2);
    assert_eq!(db.status(&k, "3").unwrap(), Some(State::Opening));
}

#[test]
fn abrupt_worker_exit_before_and_after_dispatch() {
    const CHILD_DB: &str = "TURNFORGE_CRASH_TEST_DB";
    if let Some(path) = std::env::var_os(CHILD_DB) {
        let mut db = Harness::open(path).unwrap();
        let claim = db.claim_next(&key(), "rt").unwrap().unwrap();
        if std::env::var("TURNFORGE_CRASH_STAGE").unwrap() == "sent" {
            db.bind(&claim.ticket, "native").unwrap();
        }
        // Deliberately bypass Rust destructors in the isolated child process.
        std::process::exit(42);
    }
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    let simulated_crash = |stage: &str| {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "abrupt_worker_exit_before_and_after_dispatch"])
            .env(CHILD_DB, &path)
            .env("TURNFORGE_CRASH_STAGE", stage)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(42), "{result:?}");
    };
    Harness::open(&path)
        .unwrap()
        .enqueue(&key(), "rt", "one", "hello")
        .unwrap();
    simulated_crash("opening");
    let mut db = Harness::open(&path).unwrap();
    let pending = db.pending(&key()).unwrap().unwrap();
    assert!(!pending.dispatched);
    db.cancel_open(&pending.ticket).unwrap();
    drop(db);
    simulated_crash("sent");
    let mut db = Harness::open(&path).unwrap();
    let pending = db.pending(&key()).unwrap().unwrap();
    assert!(pending.dispatched);
    assert!(matches!(db.claim_next(&key(), "rt"), Err(Error::Pending)));
    db.complete(&pending.ticket, "reconciled").unwrap();
    assert!(db.claim_next(&key(), "rt").unwrap().is_none());
    assert_eq!(db.history(&key()).unwrap()[0].output, "reconciled");
}

#[test]
fn wrong_expected_head_does_not_even_rotate_the_ticket() {
    let root = tempdir().unwrap();
    let path = root.path().join("queue");
    let mut h = Harness::open(&path).unwrap();
    let k = key();
    h.enqueue(&k, "rt", "first", "one").unwrap();
    h.enqueue(&k, "rt", "second", "two").unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let ticket = || {
        conn.query_row(
            "SELECT ticket FROM turns WHERE request='first'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    let original = ticket();
    assert!(h.claim_expected(&k, "rt", "second").unwrap().is_none());
    assert_eq!(ticket(), original);
    assert_eq!(h.status(&k, "second").unwrap(), Some(State::Queued));
    let claim = h.claim_expected(&k, "rt", "first").unwrap().unwrap();
    assert_ne!(ticket(), original);
    assert_eq!(claim.input, "one");
    let mut other = Harness::open(&path).unwrap();
    assert!(matches!(
        other.claim_expected(&k, "rt", "first"),
        Err(Error::Pending)
    ));
    h.cancel_open(&claim.ticket).unwrap();
    assert!(other.claim_expected(&k, "rt", "first").unwrap().is_some());
}
