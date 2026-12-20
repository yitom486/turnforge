//! A host-authorized single write reached through a fixed script and a local Chord reference.
#![cfg(feature = "composition")]

use agent_effects::{EffectFailure, EffectOutcome, Runtime};
use agent_effects_sqlite::SqliteStore;
use rmcp::model::{Tool, ToolAnnotations};
use rmcp_router::{
    Exposure, McpRouter,
    codemode::{ExecutionConfig, ExecutionErrorKind, ToolInvokeError, ToolInvoker},
};
use serde_json::{Map, Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use turnforge::{
    Channel, Key,
    chord::Host,
    code_mode::LocalCodeMode,
    durable::{EffectScope, traced_action},
};

struct ApprovedWrite {
    scope: EffectScope,
    runtime: Runtime<SqliteStore>,
    allowed: AtomicBool,
    writes: Arc<AtomicUsize>,
}

impl ToolInvoker for ApprovedWrite {
    fn invoke<'a>(
        &'a self,
        name: &'a str,
        args: Option<Map<String, Value>>,
    ) -> rmcp_router::BoxFuture<'a, Result<Value, ToolInvokeError>> {
        Box::pin(async move {
            let failure = |kind| ToolInvokeError {
                kind,
                message: "write unavailable".into(),
            };
            let args = args.unwrap_or_default();
            if name != "save"
                || !self.allowed.load(Ordering::SeqCst)
                || args.len() != 1
                || !args.get("body").is_some_and(Value::is_string)
            {
                return Err(failure(ExecutionErrorKind::PolicyDenied));
            }
            // Host-selected ID for exactly one approved write, outside the script.
            let effect = self
                .scope
                .write(&self.runtime, "save", "private-call", &args)
                .map_err(|_| failure(ExecutionErrorKind::Internal))?;
            let writes = self.writes.clone();
            let result = effect
                .run(traced_action(move |_| {
                    let writes = writes.clone();
                    async move {
                        tracing::info!(target: "turnforge::test", operation="apply_write");
                        writes.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, EffectFailure>(json!("private-receipt"))
                    }
                }))
                .await;
            match result {
                Ok(EffectOutcome::Committed(value)) => Ok(value),
                _ => Err(failure(ExecutionErrorKind::ToolError)),
            }
        })
    }
}

#[tokio::test]
async fn durable_write_inherits_chord_trace_and_rechecks_approval_on_replay() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("trace");
    let file = std::fs::File::create(&log).unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let tool = Arc::new(ApprovedWrite {
        scope: EffectScope::new(
            &Key::new(
                "private-work",
                "private-user",
                Channel::Topic,
                "private-project",
            ),
            "private-profile",
        )
        .unwrap(),
        runtime: Runtime::new(
            SqliteStore::open(dir.path().join("effects.db"))
                .await
                .unwrap(),
        ),
        allowed: AtomicBool::new(true),
        writes: Arc::default(),
    });
    let descriptor = Tool::new("save", "fixture", Map::new())
        .with_annotations(ToolAnnotations::new().read_only(false).destructive(false));
    let router = McpRouter::<()>::new()
        .exposure(Exposure::CODE_MODE_ONLY)
        .route("save", (descriptor, || async { String::new() }));
    let local = Arc::new(
        LocalCodeMode::new(
            &router.manifest(),
            tool.clone(),
            ExecutionConfig::builder()
                .max_tool_calls(1)
                .read_only_only(false)
                .build(),
        )
        .unwrap(),
    );
    let host = Host::<(), (), bool, _>::with_result_handler((), 2, move |changed, cancel| {
        let local = local.clone();
        async move {
            let code = if changed {
                "return await tools.save({body: 'private-change'})"
            } else {
                "return await tools.save({body: 'private-input'})"
            };
            let output = local.execute(code, &cancel).await.unwrap();
            match output.error {
                Some(error) => Err(error.kind),
                None => Ok(output.result),
            }
        }
    })
    .unwrap();
    let client = host.reference();
    let cancel = turnforge::CancellationToken::default();
    for _ in 0..2 {
        assert_eq!(
            client.call(false, &cancel).await.unwrap().unwrap(),
            "private-receipt"
        );
    }
    assert_eq!(
        client.call(true, &cancel).await.unwrap().unwrap_err(),
        ExecutionErrorKind::ToolError
    );
    tool.allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        client.call(false, &cancel).await.unwrap().unwrap_err(),
        ExecutionErrorKind::PolicyDenied
    );
    assert_eq!(tool.writes.load(Ordering::SeqCst), 1);
    let log = std::fs::read_to_string(log).unwrap();
    let writes: Vec<_> = log
        .lines()
        .filter(|line| line.contains("apply_write"))
        .collect();
    assert_eq!(writes.len(), 1, "{log}");
    assert!(
        writes[0].contains("chord.call:code_mode.execute:code_mode.tool:durable.action"),
        "{log}"
    );
    assert!(!log.contains("private-"), "{log}");
}
