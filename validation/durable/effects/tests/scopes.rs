use agent_effects::{EffectFailure, EffectOutcome, Runtime};
use agent_effects_sqlite::SqliteStore;
use std::collections::HashSet;
use turnforge::{Channel, Key, durable::EffectScope};

#[tokio::test]
async fn shared_store_does_not_mix_accounts_profiles_or_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("effects.db"))
        .await
        .unwrap();
    let runtime = Runtime::new(db);
    let mut seen = HashSet::new();
    for (workspace, user, channel, name, profile) in [
        ("w", "u", Channel::Topic, "s", "codex"),
        ("w", "u", Channel::Topic, "s", "pi"),
        ("w", "v", Channel::Topic, "s", "codex"),
        ("w", "u", Channel::Main, "s", "codex"),
        ("w", "u", Channel::Topic, "other", "codex"),
        ("other", "u", Channel::Topic, "s", "codex"),
    ] {
        let key = Key::new(workspace, user, channel, name);
        let scope = EffectScope::new(&key, profile).unwrap();
        let write = || {
            scope
                .write(&runtime, "tool.write", "same-call", "same-input")
                .unwrap()
        };
        let first = write()
            .run(|ctx| async move { Ok::<_, EffectFailure>(ctx.idempotency_key().to_string()) })
            .await
            .unwrap();
        let EffectOutcome::Committed(receipt) = first else {
            panic!("missing receipt")
        };
        assert!(seen.insert(receipt.clone()));
        let replay = write()
            .run::<String, _, _>(|_| async { panic!("duplicate dispatch") })
            .await
            .unwrap();
        assert!(matches!(replay, EffectOutcome::Committed(r) if r == receipt));
    }
}
