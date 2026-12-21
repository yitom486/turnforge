#![cfg(feature = "sqlite")]
use tempfile::tempdir;
use turnforge::{Channel, Error, Harness, Key, Start};

fn topic() -> Key {
    Key::new("workspace", "alice", Channel::Topic, "reading")
}

#[test]
fn history_page_walks_backwards_in_chronological_slices_without_decoding_older_rows() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite");
    let mut h = Harness::open(&path).unwrap();
    let k = topic();
    let other = Key::new("workspace", "alice", Channel::Topic, "other");
    for i in 0..7 {
        let id = format!("req-{i}");
        let Start::Ready { ticket, .. } = h.begin(&k, "agent", &id, &format!("q-{i}")).unwrap()
        else {
            panic!()
        };
        h.bind(&ticket, "thread-a").unwrap();
        h.complete(&ticket, &format!("a-{i}")).unwrap();
    }
    let Start::Ready { ticket, .. } = h.begin(&other, "agent", "o1", "other-q").unwrap() else {
        panic!()
    };
    h.bind(&ticket, "thread-b").unwrap();
    h.complete(&ticket, "other-a").unwrap();

    // Pending / unfinished turns never appear in history_page.
    let _ = h.begin(&k, "agent", "pending-7", "pending").unwrap();

    let mut collected = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = h.history_page(&k, cursor, 3).unwrap();
        assert_eq!(page.total, 7);
        pages += 1;
        let ids: Vec<String> = page.turns.iter().map(|t| t.request.clone()).collect();
        collected.splice(0..0, ids);
        if !page.has_more {
            assert!(page.next_before.is_none());
            break;
        }
        assert!(page.next_before.is_some());
        cursor = page.next_before;
    }
    assert_eq!(pages, 3);
    assert_eq!(
        collected,
        [
            "req-0", "req-1", "req-2", "req-3", "req-4", "req-5", "req-6"
        ]
    );

    // Corrupting the oldest row must not affect loading only the newest tail page.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE turns SET images='[{}]' WHERE request='req-0'", [])
        .unwrap();
    let tail = h.history_page(&k, None, 3).unwrap();
    assert_eq!(tail.total, 7);
    assert!(tail.has_more);
    assert_eq!(
        tail.turns
            .iter()
            .map(|t| t.request.as_str())
            .collect::<Vec<_>>(),
        ["req-4", "req-5", "req-6"]
    );
    let zero = h.history_page(&k, None, 0).unwrap();
    assert!(zero.turns.is_empty());
    assert_eq!(zero.total, 7);
    assert!(!zero.has_more);
}

#[test]
fn summaries_include_only_scoped_completed_turns_without_decoding_media() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite");
    let mut h = Harness::open(&path).unwrap();
    let other = Key::new("workspace", "alice", Channel::Topic, "writing");
    let foreign = Key::new("workspace", "bob", Channel::Topic, "reading");
    let k = topic();
    for (key, thread, id, input) in [
        (&k, "a", "1", "  首行🙂\n不显示"),
        (&other, "b", "2", "second"),
        (&k, "a", "3", "follow-up"),
        (&foreign, "c", "4", "private"),
    ] {
        let Start::Ready { ticket, .. } = h.begin(key, "agent", id, input).unwrap() else {
            panic!()
        };
        h.bind(&ticket, thread).unwrap();
        h.complete(&ticket, "output").unwrap();
    }
    h.begin(&other, "agent", "5", "pending").unwrap();
    // Deliberately corrupt a media reference in this isolated fixture.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE turns SET images='[{}]' WHERE request='2'", [])
        .unwrap();
    assert!(h.history(&other).is_err());
    let rows = h.summaries("workspace", "alice", Channel::Topic).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (&*rows[0].name, &*rows[0].title, rows[0].turn_count),
        ("reading", "首行🙂", 2)
    );
    assert_eq!((&*rows[1].title, rows[1].turn_count), ("second", 1));
    assert!(rows[0].last_sequence > rows[1].last_sequence);
    assert!(
        h.summaries("workspace", "alice", Channel::Main)
            .unwrap()
            .is_empty()
    );
    assert!(
        h.summaries("other", "alice", Channel::Topic)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn topics_continue_after_restart_without_appearing_in_main_history() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sessions.sqlite");
    let mut h = Harness::open(&path).unwrap();
    let k = topic();
    let Start::Ready { ticket, resume } = h.begin(&k, "agent", "1", "first").unwrap() else {
        panic!()
    };
    assert!(resume.is_none());
    h.bind(&ticket, "native-1").unwrap();
    h.complete(&ticket, "reply").unwrap();
    drop(h);
    let mut h = Harness::open(&path).unwrap();
    assert_eq!(
        h.list("workspace", "alice", Channel::Topic).unwrap(),
        ["reading"]
    );
    assert!(
        h.list("workspace", "alice", Channel::Main)
            .unwrap()
            .is_empty()
    );
    for other in [
        Key::new("workspace", "alice", Channel::Main, "reading"),
        Key::new("workspace", "alice", Channel::Topic, "writing"),
        Key::new("workspace", "bob", Channel::Topic, "reading"),
        Key::new("other", "alice", Channel::Topic, "reading"),
    ] {
        assert!(h.history(&other).unwrap().is_empty());
        let Start::Ready { ticket, resume } = h.begin(&other, "agent", "1", "other").unwrap()
        else {
            panic!()
        };
        assert!(resume.is_none());
        assert!(matches!(
            h.bind(&ticket, "native-1"),
            Err(Error::ThreadMismatch)
        ));
        h.cancel_open(&ticket).unwrap();
    }
    assert_eq!(h.history(&k).unwrap()[0].output, "reply");
    assert_eq!(
        h.begin(&k, "agent", "1", "first").unwrap(),
        Start::Replay {
            output: "reply".into()
        }
    );
    assert!(matches!(
        h.begin(&k, "agent", "1", "changed"),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        h.begin(&k, "wrong", "2", "next"),
        Err(Error::RuntimeMismatch)
    ));
    let Start::Ready { ticket, resume } = h.begin(&k, "agent", "2", "next").unwrap() else {
        panic!()
    };
    assert_eq!(resume.as_deref(), Some("native-1"));
    assert!(matches!(
        h.bind(&ticket, "fresh"),
        Err(Error::ThreadMismatch)
    ));
    h.bind(&ticket, "native-1").unwrap();
    h.complete(&ticket, "reply2").unwrap();
    assert_eq!(h.history(&k).unwrap().len(), 2);
}

#[test]
fn crash_or_concurrent_process_cannot_reissue_a_turn() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    let mut a = Harness::open(&path).unwrap();
    let mut b = Harness::open(&path).unwrap();
    let k = topic();
    let Start::Ready { ticket, .. } = a.begin(&k, "rt", "req", "one").unwrap() else {
        panic!()
    };
    assert!(matches!(
        b.begin(&k, "rt", "req2", "two"),
        Err(Error::Pending)
    ));
    assert!(a.complete(&ticket, "premature").is_err());
    a.bind(&ticket, "s").unwrap();
    assert!(a.cancel_open(&ticket).is_err());
    assert!(a.bind(&ticket, "s").is_err());
    drop(a);
    assert!(matches!(
        b.begin(&k, "rt", "req", "one"),
        Err(Error::Pending)
    ));
    let pending = b.pending(&k).unwrap().unwrap();
    assert_eq!(pending.request, "req");
    assert!(pending.dispatched);
    b.abandon(&pending.ticket).unwrap();
    assert!(b.complete(&ticket, "late reply").is_err());
    assert!(matches!(
        b.begin(&k, "rt", "req", "one"),
        Err(Error::Abandoned)
    ));
    assert!(b.history(&k).unwrap().is_empty());
    assert!(b.begin(&k, "rt", "req2", "two").is_ok());
}

#[test]
fn invalid_input_and_stale_handles_are_rejected() {
    let mut h = Harness::open(":memory:").unwrap();
    let k = topic();
    assert!(h.begin(&k, "agent", " ", "hello").is_err());
    assert!(
        h.begin(&Key::new("", "a", Channel::Main, "x"), "rt", "1", "hello")
            .is_err()
    );
    let Start::Ready { ticket, .. } = h.begin(&k, "agent", "id", "first").unwrap() else {
        panic!()
    };
    h.cancel_open(&ticket).unwrap();
    let Start::Ready { ticket: next, .. } = h.begin(&k, "agent", "id", "first").unwrap() else {
        panic!()
    };
    assert_ne!(ticket, next);
    assert!(h.bind(&ticket, "any").is_err());
    h.bind(&next, "new").unwrap();
    h.complete(&next, "result").unwrap();
    assert!(h.complete(&next, "another").is_err());
    assert_eq!(h.history(&k).unwrap()[0].output, "result");
}

#[test]
fn unrelated_and_future_databases_are_refused() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("foreign");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE sqliteXexample(x INTEGER)")
        .unwrap();
    assert!(matches!(Harness::open(&path), Err(Error::DatabaseFormat)));
    assert!(
        !conn
            .prepare("SELECT 1 FROM sqlite_schema WHERE name='turns'")
            .unwrap()
            .exists([])
            .unwrap()
    );

    let path = dir.path().join("future");
    drop(Harness::open(&path).unwrap());
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", i32::MAX)
        .unwrap();
    assert!(matches!(Harness::open(&path), Err(Error::DatabaseFormat)));
}

#[test]
fn simultaneous_reservations_have_one_winner() {
    use std::{
        sync::{Arc, Barrier},
        thread,
    };
    let dir = tempdir().unwrap();
    let path = dir.path().join("db");
    let barrier = Arc::new(Barrier::new(4));
    let tasks: Vec<_> = (0..4)
        .map(|i| {
            let mut db = Harness::open(&path).unwrap();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                match db.begin(&topic(), "rt", &i.to_string(), "hello") {
                    Ok(Start::Ready { .. }) => 1,
                    Err(Error::Pending) => 0,
                    result => panic!("unexpected result: {result:?}"),
                }
            })
        })
        .collect();
    assert_eq!(tasks.into_iter().map(|t| t.join().unwrap()).sum::<i32>(), 1);
}
