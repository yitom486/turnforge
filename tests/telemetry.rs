#[cfg(feature = "sqlite")]
use turnforge::{Channel, Harness, Key, Start};

#[cfg(feature = "sqlite")]
#[test]
fn counts_follow_committed_state_without_crossing_scopes() {
    let mut db = Harness::open(":memory:").unwrap();
    let key = Key::new("a", "bob", Channel::Topic, "test");
    let other = Key::new("a", "alice", Channel::Topic, "test");
    let Start::Ready { ticket, .. } = db.begin(&key, "rt", "1", "private").unwrap() else {
        panic!()
    };
    assert_eq!(db.turn_counts(&key).unwrap().opening, 1);
    db.bind(&ticket, "native").unwrap();
    assert_eq!(db.turn_counts(&key).unwrap().sent, 1);
    db.complete(&ticket, "confidential").unwrap();
    db.enqueue(&key, "rt", "2", "review").unwrap();
    db.enqueue(&key, "rt", "3", "review").unwrap();
    db.cancel_queued(&key, "2").unwrap();
    db.enqueue(&other, "rt", "4", "review").unwrap();
    let stats = db.turn_counts(&key).unwrap();
    assert_eq!(
        (
            stats.done,
            stats.queued,
            stats.cancelled,
            stats.opening,
            stats.sent
        ),
        (1, 1, 1, 0, 0)
    );
    assert_eq!(db.turn_counts(&other).unwrap().done, 0);
}

#[cfg(all(feature = "acp-runtime", feature = "sqlite"))]
#[test]
fn traces_categorize_failures_and_exclude_sensitive_fields() {
    use turnforge::acp::{AcpEngineConfig, CancellationToken};
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = output.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AcpEngineConfig::new(dir.path());
        cfg.program = dir.path().join("sensitive-executable");
        cfg.engine_runtime = "custom".into();
        let key = Key::new(
            "sensitive-work",
            "sensitive-owner",
            Channel::Topic,
            "sensitive-name",
        );
        let mut h = Harness::open(":memory:").unwrap();
        let token = CancellationToken::default();
        assert!(
            h.ask_acp(
                &key,
                "sensitive-profile",
                "sensitive-id",
                "sensitive-body",
                &cfg,
                &token
            )
            .is_err()
        );
        assert!(
            h.run_next_acp(&key, "sensitive-profile", &cfg, &token)
                .unwrap()
                .is_none()
        );
        h.enqueue_acp(
            &key,
            "sensitive-profile",
            "cached",
            "sensitive-message",
            &cfg,
        )
        .unwrap();
        let runtime = h
            .unfinished("sensitive-work", "sensitive-owner", Channel::Topic)
            .unwrap()
            .remove(0)
            .runtime;
        let claim = h.claim_next(&key, &runtime).unwrap().unwrap();
        h.bind(&claim.ticket, "sensitive-thread").unwrap();
        h.complete(&claim.ticket, "sensitive-answer").unwrap();
        assert_eq!(
            h.ask_acp(
                &key,
                "sensitive-profile",
                "cached",
                "sensitive-message",
                &cfg,
                &token
            )
            .unwrap(),
            "sensitive-answer"
        );
        token.cancel();
        assert!(
            h.run_next_acp(&key, "sensitive-profile", &cfg, &token)
                .is_err()
        );
    });
    let text = std::fs::read_to_string(output.path()).unwrap();
    for expected in [
        "engine_error",
        "empty",
        "replayed",
        "cancelled",
        "elapsed_ms",
        "run_next",
        "ask",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(
        !text.contains("runtime.turn"),
        "ACP turns were counted twice"
    );
    assert!(!text.contains("sensitive"));
}

#[cfg(feature = "chord")]
#[tokio::test]
async fn handler_inherits_trace_and_preserves_domain_errors_without_logging_payloads() {
    use turnforge::{CancellationToken, chord::Host};
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = output.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let host = Host::<(), (), &str, _>::with_result_handler((), 1, |request, _| async move {
        tokio::task::yield_now().await;
        tracing::info!("handler ran");
        Err::<(), _>(request)
    })
    .unwrap();
    let client = host.reference();
    let cancel = CancellationToken::default();
    use tracing::Instrument;
    let result = client
        .call("private-input", &cancel)
        .instrument(tracing::info_span!("caller"))
        .await;
    assert_eq!(result, Ok(Err("private-input")));
    let text = std::fs::read_to_string(output.path()).unwrap();
    assert!(text.contains("caller:chord.call:"), "{text}");
    assert!(text.contains("outcome=\"error\""), "{text}");
    assert!(text.contains("elapsed_ms="));
    assert!(!text.contains("private-input"));
}

#[test]
fn a_reused_worker_restores_its_own_subscriber_between_host_calls() {
    use turnforge::TraceContext;
    fn sink(out: &tempfile::NamedTempFile) -> impl tracing::Subscriber + Send + Sync {
        let file = out.reopen().unwrap();
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || file.try_clone().unwrap())
            .finish()
    }
    let a = tempfile::NamedTempFile::new().unwrap();
    let b = tempfile::NamedTempFile::new().unwrap();
    let worker = tempfile::NamedTempFile::new().unwrap();
    let capture = |out| {
        tracing::subscriber::with_default(sink(out), || {
            tracing::info_span!("host").in_scope(TraceContext::capture)
        })
    };
    let first = capture(&a);
    let second = capture(&b);
    let local = sink(&worker);
    std::thread::spawn(move || {
        tracing::subscriber::with_default(local, || {
            first.in_scope(|| tracing::info!("first_call"));
            tracing::info!("between_calls");
            second.in_scope(|| tracing::info!("second_call"));
            tracing::info!("after_calls");
        });
    })
    .join()
    .unwrap();
    let read = |file: &tempfile::NamedTempFile| std::fs::read_to_string(file.path()).unwrap();
    let (first, second, worker) = (read(&a), read(&b), read(&worker));
    assert_eq!(first.lines().count(), 1, "{first}");
    assert!(
        first.contains("host:") && first.contains("first_call"),
        "{first}"
    );
    assert_eq!(second.lines().count(), 1, "{second}");
    assert!(
        second.contains("host:") && second.contains("second_call"),
        "{second}"
    );
    assert_eq!(worker.lines().count(), 2, "{worker}");
    assert!(worker.contains("between_calls") && worker.contains("after_calls"));
}

#[test]
fn tool_totals_preserve_unknown_and_zero_durations() {
    use turnforge::ToolStats;
    let output = tempfile::NamedTempFile::new().unwrap();
    let file = output.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let sample = ToolStats {
            observed: 3,
            completed: 1,
            failed: 1,
            partial: true,
            ..Default::default()
        };
        sample.record();
        ToolStats {
            timed: 1,
            elapsed_ms: Some(0),
            ..sample
        }
        .record();
    });
    let text = std::fs::read_to_string(output.path()).unwrap();
    let events: Vec<_> = text.lines().collect();
    assert_eq!(events.len(), 2);
    for field in [
        "turnforge::runtime",
        r#"operation="tools""#,
        "observed=3",
        "completed=1",
        "failed=1",
        "unresolved=1",
        "partial=true",
    ] {
        assert!(events[0].contains(field), "{text}");
    }
    assert!(!events[0].contains("elapsed_ms"));
    assert!(events[1].contains("elapsed_ms=0"));
}
