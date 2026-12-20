//! Fixed scripts and in-memory tools only. No network or CLI.
use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, Tool, ToolAnnotations},
};
use rmcp_router::{
    Exposure, McpRouter,
    codemode::{
        CodeExecutor, ExecuteOutput, ExecutionConfig, ExecutionErrorKind as Kind, QuickJsExecutor,
        ToolBinding, ToolInvokeError, ToolInvoker,
    },
};
use serde_json::{Map, Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use turnforge::code_mode::{Error as LocalError, LocalCodeMode};

struct Fixture {
    offset: u64,
    hits: AtomicUsize,
    started: tokio::sync::Notify,
}
impl Fixture {
    fn new(offset: u64) -> Arc<Self> {
        Arc::new(Self {
            offset,
            hits: AtomicUsize::new(0),
            started: Default::default(),
        })
    }
    fn local(self: &Arc<Self>, limit: usize) -> Arc<LocalCodeMode> {
        Arc::new(self.local_catalog(limit))
    }

    fn local_catalog(self: &Arc<Self>, limit: usize) -> LocalCodeMode {
        let tool = |name: &'static str| {
            Tool::new(name, "fixture", Map::new())
                .with_annotations(ToolAnnotations::new().read_only(name != "write"))
        };
        let router = McpRouter::<()>::new()
            .exposure(Exposure::CODE_MODE_ONLY)
            .route("read", (tool("read"), || async { String::new() }))
            .route("wait", (tool("wait"), || async { String::new() }))
            .route("write", (tool("write"), || async { String::new() }));
        let config = ExecutionConfig::builder()
            .max_tool_calls(limit)
            .max_concurrent_executions(1)
            .read_only_only(true)
            .timeout(Duration::from_secs(3))
            .build();
        LocalCodeMode::new(&router.manifest(), self.clone(), config).unwrap()
    }

    async fn run(
        self: &Arc<Self>,
        code: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> ExecuteOutput {
        let bindings = ["read", "write", "wait"].map(|name| ToolBinding {
            mcp_name: name.to_owned(),
            path_segments: vec!["tools".into(), "demo".into(), name.into()],
            annotations: Some(ToolAnnotations::new().read_only(name != "write")),
        });
        let config = ExecutionConfig::builder()
            .max_tool_calls(limit)
            .read_only_only(true)
            .timeout(Duration::from_secs(2))
            .build();
        QuickJsExecutor::new()
            .execute(code, &bindings, self.clone(), &config, cancel)
            .await
    }
}
impl ToolInvoker for Fixture {
    fn invoke<'a>(
        &'a self,
        name: &'a str,
        args: Option<Map<String, Value>>,
    ) -> rmcp_router::BoxFuture<'a, Result<Value, ToolInvokeError>> {
        Box::pin(async move {
            self.hits.fetch_add(1, Ordering::SeqCst);
            if name == "wait" {
                self.started.notify_one();
                return std::future::pending().await;
            }
            assert_eq!(name, "read");
            Ok(json!(args.unwrap()["n"].as_u64().unwrap() + self.offset))
        })
    }
}

const SCRIPT: &str =
    "const a = await tools.demo.read({n: 2}); return await tools.demo.read({n: a});";
#[tokio::test]
async fn separate_hosts_with_identical_tool_names() {
    let a = Fixture::new(20);
    let b = Fixture::new(40);
    let (first, second) = tokio::join!(
        a.run(SCRIPT, 2, Default::default()),
        b.run(SCRIPT, 2, Default::default())
    );
    for (result, expected) in [(first, 42), (second, 82)] {
        assert!(result.ok, "{:?}", result.error);
        assert_eq!(result.result, expected);
        assert_eq!(result.tool_calls, 2);
    }
}

#[tokio::test]
async fn enforce_read_only_and_call_budget_before_dispatch() {
    for limit in [0, 1] {
        let host = Fixture::new(20);
        let denied = host
            .run("return await tools.demo.write({});", 2, Default::default())
            .await;
        assert_eq!(denied.error.unwrap().kind, Kind::PolicyDenied);
        let absent = host
            .run(
                "return await tools.demo.missing({});",
                2,
                Default::default(),
            )
            .await;
        assert!(!absent.ok);
        assert_eq!(host.hits.load(Ordering::SeqCst), 0);
        let limited = host.run(SCRIPT, limit, Default::default()).await;
        assert_eq!(limited.error.unwrap().kind, Kind::ToolCallLimit);
        assert_eq!(host.hits.load(Ordering::SeqCst), limit);
    }
}

#[tokio::test]
async fn cancel_in_flight_from_chord_without_replaying_the_tool() {
    use turnforge::chord::Host;
    let fixture = Fixture::new(20);
    let local = fixture.local(2);
    let bound = local.clone();
    let host = Host::<(), (), (), _>::new((), 1, move |_, child| {
        let bound = bound.clone();
        async move {
            bound
                .execute(
                    "await tools.wait({}); return await tools.read({n: 2});",
                    &child,
                )
                .await
                .unwrap()
        }
    })
    .unwrap();
    let client = host.reference();
    let cancel = turnforge::CancellationToken::default();
    let (out, ()) = tokio::join!(client.call((), &cancel), async {
        tokio::time::timeout(Duration::from_secs(2), fixture.started.notified())
            .await
            .unwrap();
        assert!(matches!(
            local.execute("return 42", &cancel).await,
            Err(LocalError::Busy)
        ));
        cancel.cancel();
    });
    assert_eq!(out.unwrap().error.unwrap().kind, Kind::Cancelled);
    assert_eq!(fixture.hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        local
            .execute("return 42", &Default::default())
            .await
            .unwrap()
            .result,
        42
    );
}

#[tokio::test]
async fn deadline_stops_busy_script() {
    let cfg = ExecutionConfig::builder()
        .max_steps(0)
        .timeout(Duration::from_millis(150))
        .build();
    let f = Fixture::new(20);
    let result = QuickJsExecutor::new()
        .execute("while (true) {}", &[], f.clone(), &cfg, Default::default())
        .await;
    assert_eq!(result.error.unwrap().kind, Kind::Timeout);
    assert_eq!(f.run(SCRIPT, 2, Default::default()).await.result, 42);
}

#[tokio::test]
async fn rmcp_duplex_exposes_only_meta_tools_and_dispatches_once() {
    let hits = Arc::new(AtomicUsize::new(0));
    let calls = hits.clone();
    let tool = Tool::new("ping", "Reply with a marker", Map::new());
    let router = McpRouter::new()
        .exposure(Exposure::CODE_MODE_ONLY)
        .route(
            "ping",
            (tool, move || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { "fixture-reply".to_string() }
            }),
        )
        .into_codemode();
    let (server, client) = tokio::io::duplex(16384);
    let task =
        tokio::spawn(async move { router.serve(server).await.unwrap().waiting().await.unwrap() });
    let client = ().serve(client).await.unwrap();
    let names: Vec<_> = client
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    assert!(names.iter().any(|n| n == "execute_code"));
    assert!(names.iter().any(|n| n == "search_tools"));
    assert!(!names.iter().any(|n| n == "ping"));
    let mut params = CallToolRequestParams::new("execute_code");
    params.arguments = json!({"code":"return await tools.ping({});"})
        .as_object()
        .cloned();
    let response = client.call_tool(params).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    assert!(format!("{response:?}").contains("fixture-reply"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    client.cancel().await.unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn local_code_mode_filters_catalog_and_scopes_concurrent_calls() {
    let (a, b) = (Fixture::new(10), Fixture::new(30));
    let (left, right) = (a.local(1), b.local(1));
    let declarations = left.declarations();
    assert!(declarations.contains("read"), "{declarations}");
    assert!(!declarations.contains("write"), "{declarations}");
    let cancel = turnforge::CancellationToken::default();
    let code = "return await tools.read({n: 2})";
    let (first, second) = tokio::join!(left.execute(code, &cancel), right.execute(code, &cancel));
    assert_eq!(first.unwrap().result, 12);
    assert_eq!(second.unwrap().result, 32);
    for code in [
        "return await tools.write({})",
        "return await tools.unknown({})",
    ] {
        assert!(!left.execute(code, &cancel).await.unwrap().ok);
    }
    let limited = left
        .execute(
            "await tools.read({n: 1}); return await tools.read({n: 2});",
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(limited.error.unwrap().kind, Kind::ToolCallLimit);
    cancel.cancel();
    let result = right.execute(code, &cancel).await.unwrap();
    assert_eq!(result.error.unwrap().kind, Kind::Cancelled);
    assert_eq!(a.hits.load(Ordering::SeqCst), 2);
    assert_eq!(b.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unmarked_routes_are_not_exposed_by_default() {
    let fixture = Fixture::new(1);
    let tool = Tool::new("read", "read", Map::new());
    let router = McpRouter::<()>::new().route("read", (tool, || async { String::new() }));
    let local = LocalCodeMode::new(
        &router.manifest(),
        fixture.clone(),
        ExecutionConfig::default(),
    )
    .unwrap();
    let result = local
        .execute("return await tools.read({n: 1})", &Default::default())
        .await
        .unwrap();
    assert!(!result.ok);
    assert_eq!(fixture.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn local_timeout_and_pre_cancel_are_visible_without_script_or_output() {
    // Keep tracing callsites dynamic while other tests run without a subscriber.
    let _quiet = tracing::subscriber::set_default(tracing::subscriber::NoSubscriber::default());
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = output.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let fixture = Fixture::new(1);
    let config = ExecutionConfig::builder()
        .max_steps(0)
        .timeout(Duration::from_millis(150))
        .max_concurrent_executions(1)
        .build();
    let local =
        LocalCodeMode::new(&McpRouter::<()>::new().manifest(), fixture.clone(), config).unwrap();
    let cancel = turnforge::CancellationToken::default();
    let timeout = local
        .execute("/* private-script */ while(true) {}", &cancel)
        .await
        .unwrap();
    assert_eq!(timeout.error.unwrap().kind, Kind::Timeout);
    let result = local
        .execute("return 'private-result'", &cancel)
        .await
        .unwrap();
    assert_eq!(result.result, "private-result");
    cancel.cancel();
    let denied = local.execute("return 1", &cancel).await.unwrap();
    assert_eq!(denied.error.unwrap().kind, Kind::Cancelled);
    let log = std::fs::read_to_string(output.path()).unwrap();
    for field in [
        "code_mode.execute",
        "outcome=\"timeout\"",
        "outcome=\"cancelled\"",
        "outcome=\"ok\"",
        "tool_calls=0",
        "elapsed_ms=",
    ] {
        assert!(log.contains(field), "{log}");
    }
    assert!(!log.contains("private-"));
    assert_eq!(fixture.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn revoked_scope_stops_active_and_future_scripts_without_cancelling_other_scopes() {
    let left = Fixture::new(20);
    let right = Fixture::new(40);
    let revoke = turnforge::CancellationToken::default();
    let scope = left.local_catalog(2).with_revocation(revoke.clone());
    let other = right.local_catalog(2).with_revocation(Default::default());
    let caller = turnforge::CancellationToken::default();
    let script = "await tools.wait({}); return await tools.read({n: 2});";
    let (running, ()) = tokio::join!(scope.execute(script, &caller), async {
        tokio::time::timeout(Duration::from_secs(2), left.started.notified())
            .await
            .unwrap();
        revoke.cancel();
    });
    assert_eq!(running.unwrap().error.unwrap().kind, Kind::Cancelled);
    assert!(!caller.is_cancelled());
    let read = "return await tools.read({n: 2});";
    let denied = scope.execute(read, &caller).await.unwrap();
    assert_eq!(denied.error.unwrap().kind, Kind::Cancelled);
    assert_eq!(denied.tool_calls, 0);
    assert_eq!(left.hits.load(Ordering::SeqCst), 1);
    assert_eq!(other.execute(read, &caller).await.unwrap().result, 42);
    assert_eq!(right.hits.load(Ordering::SeqCst), 1);
}
