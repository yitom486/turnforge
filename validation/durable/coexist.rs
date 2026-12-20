//! Copied into the temporary workspace by the instructions in README.md.
use agent_effects::{EffectFailure, EffectKind, EffectOutcome, Runtime};
use agent_effects_sqlite::SqliteStore;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use turnforge::{Channel, Harness, Key, Start};

#[tokio::test(flavor = "current_thread")]
async fn both_stores_replay_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    for replay in [false, true] {
        let store = SqliteStore::open(dir.path().join("effects.sqlite"))
            .await
            .unwrap();
        let rt = Runtime::builder(store).build();
        rt.recover().await.unwrap();
        let path = dir.path().join("turnforge.sqlite");
        tokio::task::spawn_blocking(move || {
            let mut db = Harness::open(path).unwrap();
            let key = Key::new("test", "account", Channel::Topic, "thread");
            match db.begin(&key, "runtime", "request", "input").unwrap() {
                Start::Ready { ticket, .. } => {
                    assert!(!replay);
                    db.bind(&ticket, "thread").unwrap();
                    db.complete(&ticket, "turn receipt").unwrap();
                }
                Start::Replay { output } => {
                    assert!(replay);
                    assert_eq!(output, "turn receipt");
                }
            }
        })
        .await
        .unwrap();
        let counter = calls.clone();
        let outcome = rt
            .effect("tool.write", "request")
            .kind(EffectKind::IrreversibleWrite)
            .input("input")
            .run(move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
                async { Ok::<_, EffectFailure>("effect receipt".to_owned()) }
            })
            .await
            .unwrap();
        assert!(matches!(outcome, EffectOutcome::Committed(s) if s == "effect receipt"));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        rt.store().pool().close().await;
    }
}
