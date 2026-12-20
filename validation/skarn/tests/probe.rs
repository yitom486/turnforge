//! In-memory, deterministic tools only. No real CLI or remote provider.
use skarn_codemode::{Engine, ExecLimits, InProcessBridge, ToolBridge};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn tools(offset: u64, hits: &Arc<AtomicUsize>) -> Arc<dyn ToolBridge> {
    let calls = hits.clone();
    Arc::new(
        InProcessBridge::new().with_tool("demo", "read", "Read a fixture", move |input| {
            calls.fetch_add(1, Ordering::SeqCst);
            let args: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok((args["n"].as_u64().ok_or("missing n")? + offset).to_string())
        }),
    )
}

const SCRIPT: &str = "const a = await skarn.server('demo').read({n: 2}); return await skarn.server('demo').read({n: a});";

#[tokio::test]
async fn typed_script_and_independent_catalogs() {
    let engine = Engine::with_defaults();
    let a = Arc::new(AtomicUsize::new(0));
    let b = Arc::new(AtomicUsize::new(0));
    for (scope, calls) in [(20, &a), (40, &b)] {
        let result = engine
            .run(
                &SCRIPT.replace("const a =", "const a: number ="),
                tools(scope, calls),
            )
            .await
            .unwrap();
        assert!(result.ok, "{:?}", result.error);
        assert_eq!(result.value, 2 + 2 * scope);
        assert_eq!(result.tool_calls, 2);
    }
    let denied = engine
        .run(
            "return await skarn.server('demo').write({});",
            tools(20, &a),
        )
        .await
        .unwrap();
    assert!(!denied.ok);
    assert_eq!((a.load(Ordering::SeqCst), b.load(Ordering::SeqCst)), (2, 2));
}

#[tokio::test]
async fn call_limits_bound_actual_dispatches() {
    for limit in [0, 1] {
        let hits = Arc::new(AtomicUsize::new(0));
        let engine = Engine::new(ExecLimits {
            max_tool_calls: limit,
            ..Default::default()
        });
        let result = engine.run(SCRIPT, tools(20, &hits)).await.unwrap();
        assert!(!result.ok);
        assert!(result.error.unwrap().contains("budget"));
        assert_eq!(hits.load(Ordering::SeqCst), limit);
    }
}

#[tokio::test]
async fn deadline_interrupts_busy_script_and_next_run_works() {
    let engine = Engine::new(ExecLimits {
        wall_clock: Duration::from_millis(150),
        ..Default::default()
    });
    let hits = Arc::new(AtomicUsize::new(0));
    let bridge = tools(20, &hits);
    let err = engine
        .run("while (true) {}", bridge.clone())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("interrupted"), "{err}");
    assert_eq!(engine.run(SCRIPT, bridge).await.unwrap().value, 42);
}

// Skarn's ToolBridge is not Send. Construct and consume it entirely on
// one blocking worker and pass only the resulting value back to Chord.
#[tokio::test]
async fn chord_can_run_skarn_on_an_isolated_worker() {
    use turnforge::{CancellationToken, chord::Host};
    let host = Host::<(), (), u64, _>::new((), 1, |offset, child| async move {
        tokio::task::spawn_blocking(move || {
            if child.is_cancelled() {
                return None;
            }
            let hits = Arc::new(AtomicUsize::new(0));
            let result = tokio::runtime::Handle::current()
                .block_on(Engine::with_defaults().run(SCRIPT, tools(offset, &hits)))
                .unwrap();
            assert!(result.ok);
            Some(result.value)
        })
        .await
        .unwrap()
    })
    .unwrap();
    let reference = host.reference();
    let cancel = CancellationToken::default();
    let result = reference.call(20, &cancel).await.unwrap().unwrap();
    assert_eq!(result, 42);
}
