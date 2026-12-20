use agent_effects::store::EffectStore;
#[path = "../../fixture.rs"]
mod fixture;
use agent_effects::{EffectFailure, EffectOutcome, ManualClock, Resolution, Runtime};
use agent_effects_sqlite::SqliteStore;
use std::time::Duration;
use turnforge::{Channel, Key, durable::EffectScope};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let phase = fixture::phase();
    let clock = ManualClock::default();
    if matches!(phase.as_str(), "restart" | "reconcile" | "replay") {
        clock.advance(Duration::from_secs(120));
    }
    let store = SqliteStore::open("state.sqlite").await.unwrap();
    let rt = Runtime::builder(store).clock(clock).build();
    rt.recover().await.unwrap();
    let key = Key::new("test", "account", Channel::Topic, "thread");
    let scope = EffectScope::new(&key, "runtime").unwrap();
    let run = || async {
        scope
            .write(&rt, "tool.write", "request", fixture::input())
            .unwrap()
            .remote_idempotency(std::env::args().nth(3).as_deref() == Some("declared"))
            .run(|ctx| async move {
                Ok::<_, EffectFailure>(fixture::send(&ctx.idempotency_key().to_string()))
            })
            .await
    };
    if phase == "changed" {
        assert!(matches!(
            run().await,
            Err(agent_effects::RuntimeError::InputMismatch { .. })
        ));
        std::process::exit(11);
    }
    let mut outcome = run().await.unwrap();
    if let EffectOutcome::NeedsIntervention { id } = outcome {
        if phase == "restart" {
            std::process::exit(10)
        }
        assert_eq!(phase, "reconcile");
        let key = rt
            .store()
            .get(id)
            .await
            .unwrap()
            .unwrap()
            .key
            .idempotency_key()
            .to_string();
        let resolution = if fixture::applied(&key) {
            Resolution::Applied {
                output: Some("receipt-42".into()),
            }
        } else {
            Resolution::Retry
        };
        rt.resolve(id, resolution, "test", "checked external fixture")
            .await
            .unwrap();
        outcome = run().await.unwrap();
    }
    match outcome {
        EffectOutcome::Committed(value) => fixture::committed(&value),
        other => panic!("{other:?}"),
    }
}
