#[path = "../../fixture.rs"]
mod fixture;
use durare::{DurableContext, DurableEngine, Error, SqliteProvider, StepCtx, WorkflowOptions};
use std::sync::Arc;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let phase = fixture::phase();
    let db = SqliteProvider::connect("sqlite://state.sqlite")
        .await
        .unwrap();
    let mut engine = DurableEngine::new(Arc::new(db)).await.unwrap();
    engine.register(
        "request",
        |ctx: DurableContext, _input: String| async move {
            ctx.step("tool.write", |step: StepCtx| async move {
                Ok::<_, Error>(fixture::send(&step.idempotency_key_for("write")))
            })
            .await
        },
    );
    let recovered = engine.recover().await.unwrap();
    let handle = if recovered == 1 {
        assert_eq!(phase, "restart");
        engine.retrieve_workflow::<String>("request").await.unwrap()
    } else {
        assert_eq!(recovered, 0);
        engine
            .start::<_, String>(
                "request",
                fixture::input().to_owned(),
                WorkflowOptions::with_id("request"),
            )
            .await
            .unwrap()
    };
    fixture::committed(&handle.result().await.unwrap());
}
