//! Export real TurnForge spans to memory only. Each test owns its subscriber.
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tracing::Instrument;
use tracing_subscriber::prelude::*;
use turnforge::{CancellationToken, chord::Host};

#[tokio::test]
async fn concurrent_chord_calls_keep_their_parent_and_do_not_export_payloads() {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("turnforge-probe")));
    let _guard = tracing::subscriber::set_default(subscriber);
    let host =
        Host::<(), (), &'static str, _>::with_result_handler((), 2, |request, _| async move {
            tokio::task::yield_now().await;
            async move {
                if request == "private-input" {
                    Ok("private-answer")
                } else {
                    Err("private-error")
                }
            }
            .instrument(tracing::info_span!("tool.call"))
            .await
        })
        .unwrap();
    let client = host.reference();
    let cancel = CancellationToken::default();
    let (a, b) = tokio::join!(
        client
            .call("private-input", &cancel)
            .instrument(tracing::info_span!("first")),
        client
            .call("private-other", &cancel)
            .instrument(tracing::info_span!("second"))
    );
    assert_eq!(a.unwrap(), Ok("private-answer"));
    assert_eq!(b.unwrap(), Err("private-error"));
    cancel.cancel();
    assert_eq!(
        client.call("private-aborted", &cancel).await,
        Err(turnforge::chord::Error::Cancelled)
    );
    provider.force_flush().unwrap();
    let spans = exporter.get_finished_spans().unwrap();
    assert_eq!(spans.len(), 7);
    assert!(
        spans
            .iter()
            .any(|s| s.name == "chord.call" && field(s, "outcome") == "cancelled")
    );
    assert!(!format!("{spans:?}").contains("private-"));
    let root = |name: &str| spans.iter().find(|s| s.name == name).unwrap();
    assert_ne!(
        root("first").span_context.trace_id(),
        root("second").span_context.trace_id()
    );
    for name in ["first", "second"] {
        let outer = root(name);
        let find = |name: &str| {
            spans
                .iter()
                .find(|s| {
                    s.name == name && s.span_context.trace_id() == outer.span_context.trace_id()
                })
                .unwrap()
        };
        let call = find("chord.call");
        assert_eq!(
            field(call, "outcome"),
            if name == "first" { "ok" } else { "error" }
        );
        assert_eq!(field(call, "cancel_requested"), "false");
        assert_eq!(call.parent_span_id, outer.span_context.span_id());
        assert_eq!(
            find("tool.call").parent_span_id,
            call.span_context.span_id()
        );
        assert!(call.end_time >= call.start_time);
    }
}

#[cfg(feature = "acp")]
#[test]
fn acp_empty_replay_and_cancel_emit_safe_outcomes() {
    use turnforge::{Channel, Harness, Key, acp::AcpEngineConfig};
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("turnforge-acp")));
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut db = Harness::open(":memory:").unwrap();
    let key = Key::new(
        "private-scope",
        "private-user",
        Channel::Main,
        "private-session",
    );
    let mut config = AcpEngineConfig::new(std::env::current_dir().unwrap());
    config.engine_runtime = "custom".into();
    config.program = std::env::current_dir()
        .unwrap()
        .join("private-nonexistent-program");
    let token = CancellationToken::default();
    let profile = "private-profile";
    let request = "private-id";
    let body = "private-body";
    assert!(
        db.run_next_acp(&key, profile, &config, &token)
            .unwrap()
            .is_none()
    );
    db.enqueue_acp(&key, profile, request, body, &config)
        .unwrap();
    let runtime = db
        .unfinished("private-scope", "private-user", Channel::Main)
        .unwrap()
        .remove(0)
        .runtime;
    let claim = db.claim_next(&key, &runtime).unwrap().unwrap();
    db.bind(&claim.ticket, "private-thread").unwrap();
    db.complete(&claim.ticket, "private-answer").unwrap();
    assert_eq!(
        db.ask_acp(&key, profile, request, body, &config, &token)
            .unwrap(),
        "private-answer"
    );
    token.cancel();
    assert!(db.run_next_acp(&key, profile, &config, &token).is_err());
    let step = turnforge::Step {
        id: "private-step".into(),
        input: "private-step-input".into(),
    };
    db.start_workflow(&key, "private-run", &[step]).unwrap();
    provider.force_flush().unwrap();
    let spans = exporter.get_finished_spans().unwrap();
    assert!(!format!("{spans:?}").contains("private-"));
    let workflow = spans
        .iter()
        .find(|s| s.name == "workflow.operation")
        .unwrap();
    assert_eq!(field(workflow, "outcome"), "ok");
    assert!(field(workflow, "elapsed_ms").parse::<u64>().is_ok());
    let spans: Vec<_> = spans.iter().filter(|s| s.name == "acp.turn").collect();
    assert_eq!(spans.len(), 3);
    for (span, expected) in spans.iter().zip(["empty", "replayed", "cancelled"]) {
        let event = span
            .events
            .iter()
            .find(|e| e.attributes.iter().any(|a| a.key.as_str() == "outcome"))
            .unwrap();
        let get = |name: &str| {
            event
                .attributes
                .iter()
                .find(|a| a.key.as_str() == name)
                .unwrap()
                .value
                .to_string()
        };
        assert_eq!(get("outcome"), expected);
        assert_eq!(field(span, "outcome"), expected);
        assert_eq!(field(span, "elapsed_ms"), get("elapsed_ms"));
        assert!(get("elapsed_ms").parse::<u64>().is_ok());
    }
}

fn field(span: &opentelemetry_sdk::trace::SpanData, name: &str) -> String {
    span.attributes
        .iter()
        .find(|a| a.key.as_str() == name)
        .unwrap_or_else(|| panic!("missing {name} on {}", span.name))
        .value
        .to_string()
}

#[tokio::test]
async fn calls_report_one_outcome_even_when_the_caller_stops_waiting() {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("turnforge-lifecycle")));
    let _guard = tracing::subscriber::set_default(subscriber);
    let host = Host::<(), (), &'static str, _>::new((), 2, |request, token| async move {
        match request {
            "private-wait" => std::future::pending().await,
            "private-late" => {
                token.cancel();
                "private-reply"
            }
            _ => panic!("unexpected dispatch"),
        }
    })
    .unwrap();
    let client = host.reference();
    let cancel = CancellationToken::default();
    tokio::select! {
        biased;
        _ = client.call("private-wait", &cancel) => panic!("must stay pending"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(
        client.call("private-late", &cancel).await.unwrap(),
        "private-reply"
    );
    assert!(!cancel.is_cancelled());
    cancel.cancel();
    assert_eq!(
        client.call("private-aborted", &cancel).await,
        Err(turnforge::chord::Error::Cancelled)
    );
    drop(host);
    assert_eq!(
        client
            .call("private-closed", &CancellationToken::default())
            .await,
        Err(turnforge::chord::Error::Closed)
    );
    provider.force_flush().unwrap();
    let spans = exporter.get_finished_spans().unwrap();
    assert!(!format!("{spans:?}").contains("private-"));
    assert_eq!(spans.len(), 4);
    for (span, expected) in spans
        .iter()
        .zip(["dropped", "returned", "cancelled", "closed"])
    {
        assert_eq!(span.name, "chord.call");
        assert_eq!(field(span, "outcome"), expected);
        assert!(field(span, "elapsed_ms").parse::<u64>().is_ok());
        assert_eq!(span.events.len(), 1);
        assert!(
            span.events
                .iter()
                .next()
                .unwrap()
                .attributes
                .iter()
                .any(|a| a.key.as_str() == "outcome" && a.value.to_string() == expected)
        );
    }
    assert_eq!(field(&spans[1], "cancel_requested"), "true");
}
