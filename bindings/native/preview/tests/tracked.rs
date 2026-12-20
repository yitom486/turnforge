#![cfg(feature = "sqlite")]
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use turnforge_native::{
    Channel, Harness, Key, State, UsageScope,
    native::{ClientError, Error},
    runtime::*,
    tracked::{Restore, Run, Submission, TrackedGroup, measurements},
};

#[cfg(feature = "runtime-mcp")]
#[path = "tracked/mcp.rs"]
mod mcp;

fn program(codex: bool) -> PathBuf {
    let dir = PathBuf::from(std::env::var_os("TURNFORGE_RUNTIME_PEERS").unwrap());
    dir.join(format!(
        "{}{}",
        if codex {
            "codex-test-server"
        } else {
            "runtime-test-agent"
        },
        std::env::consts::EXE_SUFFIX
    ))
}
fn key(cwd: &Path, topic: &str) -> Key {
    Key::new(cwd.to_str().unwrap(), "owner", Channel::Topic, topic)
}
fn live(s: Submission) -> (TurnHandle, Run) {
    let Submission::Live { handle, run } = s else {
        panic!("unexpected replay")
    };
    (handle, run)
}
async fn active(h: &mut TurnHandle) {
    while !h.snapshot().running {
        h.changed().await.expect("no output");
    }
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn concurrent_ledger_turns_settle_separately_and_replay_is_silent() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let db = cwd.join("db");
    let ledger = Harness::open(&db).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let g = Launch::new(lookup("codex").unwrap(), &bin)
        .sessions(cwd)
        .unwrap();
    let mut g = TrackedGroup::new(
        g,
        Harness::open(&db).unwrap(),
        "account/codex".into(),
        "owner".into(),
        Restore::Resume,
        move |note| {
            if let SessionUpdate::AgentMessageChunk(chunk) = note.update
                && let ContentBlock::Text(t) = chunk.content
            {
                sink.lock().unwrap().push((note.session_id, t.text))
            }
        },
    )
    .unwrap();
    let a = key(cwd, "a");
    let b = key(cwd, "b");
    let (mut first, run) = live(g.start(&a, "same", "hold", &[]).await.unwrap());
    assert_eq!(ledger.status(&a, "same").unwrap(), Some(State::Opening));
    let later = async {
        active(&mut first).await;
        assert_eq!(ledger.status(&a, "same").unwrap(), Some(State::Sent));
        let submission = g.start(&b, "same", "hold", &[]).await.unwrap();
        #[cfg(feature = "chord")]
        let (submission, observer) = submission.observed();
        let (mut second, other) = live(submission);
        let (result, ()) = tokio::join!(other, async {
            active(&mut second).await;
            assert!(second.cancel());
        });
        assert!(matches!(result, Err(Error::Client(ClientError::Cancelled))));
        assert_eq!(ledger.status(&b, "same").unwrap(), Some(State::Cancelled));
        #[cfg(feature = "chord")]
        assert_eq!(
            observer.snapshot(),
            turnforge_native::native::Phase::Cancelled
        );
        g.release(&second.snapshot().session_id).await.unwrap();
        assert_eq!(
            g.actions(&first.snapshot().session_id).unwrap().state,
            SessionState::Busy
        );
        first.steer("continue").await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        tokio::join!(run, later)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().output, "readycontinued");
    assert_eq!(first.snapshot().outcome, Outcome::Completed);
    let observation = ledger
        .turn_evidence(&a, "account/codex", "same")
        .unwrap()
        .unwrap();
    assert_eq!(
        observation.outcome,
        turnforge_native::TurnOutcome::Completed
    );
    assert!(observation.accepted && observation.running && !observation.queued);
    assert_eq!(
        ledger
            .turn_evidence(&b, "account/codex", "same")
            .unwrap()
            .unwrap()
            .outcome,
        turnforge_native::TurnOutcome::Cancelled
    );
    let n = seen.lock().unwrap().len();
    assert!(
        matches!(g.start(&a,"same","hold",&[]).await.unwrap(),Submission::Replay(s) if s=="readycontinued")
    );
    assert_eq!(seen.lock().unwrap().len(), n);
    let id = first.snapshot().session_id;
    g.release(&id).await.unwrap();
    let (next, run) = live(g.start(&a, "fresh", "again", &[]).await.unwrap());
    assert_eq!(next.snapshot().session_id, id);
    assert_eq!(run.await.unwrap().output, id.to_string());
    assert!(!first.cancel());
    g.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn repeated_native_ids_and_request_ids_do_not_cross_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    // Pi's peer returns a fixed session UUID for independent processes.
    fs::write(cwd.join("confirm"), "").unwrap();
    let bin = program(false);
    let db = cwd.join("db");
    let ledger = Harness::open(&db).unwrap();
    let open = |account: &str| {
        let g = Launch::new(lookup("pi").unwrap(), &bin)
            .sessions(cwd)
            .unwrap();
        TrackedGroup::new(
            g,
            Harness::open(&db).unwrap(),
            format!("pi/{account}"),
            account.into(),
            Restore::Resume,
            |_| {},
        )
        .unwrap()
    };
    let mut a = open("first");
    let mut b = open("second");
    let key = |account: &str| Key::new(cwd.to_str().unwrap(), account, Channel::Topic, "topic");
    #[cfg(all(feature = "chord", feature = "runtime-events"))]
    {
        // Both Pi processes use session UUID and tool ID "t" from the same fixture.
        let first = a
            .start(&key("first"), "metrics", "activity", &[])
            .await
            .unwrap();
        let second = b.start(&key("second"), "metrics", "hi", &[]).await.unwrap();
        let left = first.metrics().unwrap();
        let right = second.metrics().unwrap();
        let (ha, first) = live(first);
        let (hb, second) = live(second);
        assert_eq!(ha.snapshot().session_id, hb.snapshot().session_id);
        let (ra, rb) = tokio::join!(first, second);
        ra.unwrap();
        rb.unwrap();
        let failed = left.snapshot().tools;
        let succeeded = right.snapshot().tools;
        assert_eq!(
            (failed.observed, failed.failed, failed.completed),
            (1, 1, 0)
        );
        assert_eq!(
            (succeeded.observed, succeeded.failed, succeeded.completed),
            (1, 0, 1)
        );
    }
    let (mut ha, first) = live(a.start(&key("first"), "same", "hold", &[]).await.unwrap());
    let (mut hb, second) = live(b.start(&key("second"), "same", "hold", &[]).await.unwrap());
    assert_eq!(ha.snapshot().session_id, hb.snapshot().session_id);
    let (lost, completed, ()) = tokio::join!(first, second, async {
        tokio::join!(active(&mut ha), active(&mut hb));
        assert!(ha.cancel());
        hb.steer("append").await.unwrap();
    });
    assert!(matches!(lost, Err(Error::Client(ClientError::Cancelled))));
    assert_eq!(completed.unwrap().output, "hold");
    assert_eq!(
        ledger.status(&key("first"), "same").unwrap(),
        Some(State::Cancelled)
    );
    assert_eq!(
        ledger.status(&key("second"), "same").unwrap(),
        Some(State::Done {
            output: "hold".into()
        })
    );
    a.disconnect().await.unwrap();
    b.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn dropped_openings_release_and_lost_writes_stay_pending() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let db = cwd.join("db");
    let ledger = Harness::open(&db).unwrap();
    let g = Launch::new(lookup("codex").unwrap(), &bin)
        .sessions(cwd)
        .unwrap();
    let g = TrackedGroup::new(
        g,
        Harness::open(&db).unwrap(),
        "account/codex".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    let k = key(cwd, "chat");
    #[cfg(feature = "native-events")]
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(feature = "native-events")]
    let mut g = g.with_native_events(move |_, request, event| {
        if let NativePayload::Finished { execution, result } = event.payload {
            assert!(result.is_err());
            tx.send((request.to_owned(), execution.outcome)).unwrap();
        }
    });
    #[cfg(not(feature = "native-events"))]
    let mut g = g;
    let submission = g.start(&k, "first", "never", &[]).await.unwrap();
    #[cfg(feature = "chord")]
    let (submission, observer) = submission.observed();
    let (h, run) = live(submission);
    drop(run);
    #[cfg(feature = "chord")]
    assert_eq!(
        observer.snapshot(),
        turnforge_native::native::Phase::CheckReceipt
    );
    assert_eq!(h.snapshot().outcome, Outcome::NotSent);
    assert_eq!(ledger.status(&k, "first").unwrap(), None);
    g.release(&h.snapshot().session_id).await.unwrap();
    let (h, run) = live(g.start(&k, "lost", "exit", &[]).await.unwrap());
    assert!(run.await.is_err());
    assert_eq!(h.snapshot().outcome, Outcome::Unknown);
    assert_eq!(
        Harness::open(&db)
            .unwrap()
            .turn_evidence(&k, "account/codex", "lost")
            .unwrap()
            .unwrap()
            .outcome,
        turnforge_native::TurnOutcome::Unknown
    );
    assert_eq!(ledger.status(&k, "lost").unwrap(), Some(State::Sent));
    #[cfg(feature = "native-events")]
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [("lost".into(), Outcome::Unknown)]
    );
    for request in ["lost", "new"] {
        assert!(matches!(
            g.start(&k, request, "exit", &[]).await,
            Err(Error::Ledger(turnforge_native::Error::Pending))
        ));
    }
    let lost = h.snapshot().session_id;
    assert_eq!(g.actions(&lost).unwrap().state, SessionState::Invalid);
    g.release(&lost).await.unwrap();
    assert_eq!(g.actions(&lost).unwrap().state, SessionState::Missing);
    assert!(matches!(
        g.start(&k, "after-release", "next", &[]).await,
        Err(Error::Ledger(turnforge_native::Error::Pending))
    ));
    let _ = g.disconnect().await;
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn acp_usage_and_strict_load_preserve_the_account_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let db = cwd.join("db");
    let k = key(cwd, "chat");
    let open = |restore| {
        TrackedGroup::new(
            Launch::new(lookup("opencode").unwrap(), &bin)
                .sessions(cwd)
                .unwrap(),
            Harness::open(&db).unwrap(),
            "account/agent".into(),
            "owner".into(),
            restore,
            |_| {},
        )
        .unwrap()
    };
    let mut g = open(Restore::Load);
    let submission = g.start(&k, "1", "hi", &[]).await.unwrap();
    #[cfg(feature = "chord")]
    let metrics = submission.metrics().unwrap();
    let (h, run) = live(submission);
    let reply = run.await.unwrap();
    let rows: Vec<_> = measurements(&reply.report.usage).collect();
    #[cfg(feature = "chord")]
    {
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.usage, rows);
        assert_eq!(
            (snapshot.context_used, snapshot.context_limit),
            (Some(9), Some(128))
        );
        assert_eq!(snapshot.tools.unresolved(), 1);
        assert_eq!(snapshot.tools.elapsed_ms, None);
    }
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, UsageScope::Session);
    assert_eq!(
        (rows[0].1.cost_usd, rows[0].1.context_used),
        (Some(0.25), Some(9))
    );
    assert_eq!(rows[1].0, UsageScope::Snapshot);
    assert_eq!(
        (rows[1].1.total_tokens, rows[1].1.cached_read_tokens),
        (Some(100), Some(30))
    );
    let foreign = Key::new(cwd.to_str().unwrap(), "other", Channel::Topic, "chat");
    assert!(matches!(
        g.start(&foreign, "1", "hi", &[]).await,
        Err(Error::Ledger(turnforge_native::Error::RuntimeMismatch))
    ));
    g.disconnect().await.unwrap();
    let mut wrong = open(Restore::Resume);
    assert!(matches!(
        wrong.start(&k, "2", "next", &[]).await,
        Err(Error::Client(ClientError::RestoreUnsupported))
    ));
    assert_eq!(Harness::open(&db).unwrap().status(&k, "2").unwrap(), None);
    wrong.disconnect().await.unwrap();
    let mut g = open(Restore::Load);
    let (h2, run) = live(g.start(&k, "2", "next", &[]).await.unwrap());
    assert_eq!(h2.snapshot().session_id, h.snapshot().session_id);
    assert_eq!(run.await.unwrap().output, "next");
    g.disconnect().await.unwrap();
}

#[test]
fn telemetry_keeps_unknown_cost_and_missing_counters_out_of_turn_totals() {
    let mut usage = UsageSnapshot::default();
    usage.turn = Some(Usage::new(10, 7, 3).cached_read_tokens(2));
    usage.session = Some(Usage::new(50, 34, 16));
    usage.unscoped_cost = Some(agent_client_protocol::v1::schema::Cost::new(
        42.0, "credits",
    ));
    usage.context_limit = Some(512);
    let rows: Vec<_> = measurements(&usage).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1.total_tokens, Some(10));
    assert_eq!(rows[0].1.cached_write_tokens, None);
    assert_eq!(rows[1].1.total_tokens, Some(50));
    assert_eq!(rows[1].1.context_used, None);
    assert_eq!(rows[1].1.context_limit, Some(512));
    assert!(rows.iter().all(|(_, m)| m.cost_usd.is_none()));
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn native_media_rejection_precedes_dispatch_and_valid_text_remains_replayable() {
    for name in ["claude", "pi"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let bin = program(false);
        let db = cwd.join("db");
        let k = key(cwd, "topic");
        let group = Launch::new(lookup(name).unwrap(), &bin)
            .sessions(cwd)
            .unwrap();
        let mut g = TrackedGroup::new(
            group,
            Harness::open(&db).unwrap(),
            name.into(),
            "owner".into(),
            Restore::Resume,
            |_| {},
        )
        .unwrap();
        let wav = turnforge_native::Attachment::audio("audio/wav", b"RIFF\x04\0\0\0WAVE".to_vec())
            .unwrap();
        assert!(matches!(
            g.start(&k, "audio", "listen", &[wav]).await,
            Err(Error::Client(ClientError::UnsupportedBlock("audio")))
        ));
        assert_eq!(
            Harness::open(&db).unwrap().status(&k, "audio").unwrap(),
            None
        );
        let (_, run) = live(g.start(&k, "text", "hi", &[]).await.unwrap());
        let receipt = run.await.unwrap();
        assert_eq!(receipt.report.usage.turn.unwrap().total_tokens, 9);
        assert!(
            matches!(g.start(&k, "text", "hi", &[]).await.unwrap(), Submission::Replay(s) if s == receipt.output)
        );
        g.disconnect().await.unwrap();
    }
}

#[cfg(feature = "chord")]
#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn observed_group_preserves_replay_and_ambiguous_delivery() {
    use turnforge_native::{chord::Error as ChordError, native::Phase};
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("codex").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(cwd.join("db")).unwrap(),
        "profile".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    let k = key(cwd, "chat");
    let (submission, view) = jobs.start(&k, "a", "hold", &[]).await.unwrap().observed();
    let (mut handle, run) = live(submission);
    let (reply, ()) = tokio::join!(run, async {
        active(&mut handle).await;
        assert_eq!(view.snapshot(), Phase::Executing);
        handle.steer("continue").await.unwrap();
    });
    assert_eq!(reply.unwrap().output, "readycontinued");
    assert_eq!(view.snapshot(), Phase::Completed);
    let (submission, replayed) = jobs.start(&k, "a", "hold", &[]).await.unwrap().observed();
    assert!(matches!(submission, Submission::Replay(_)));
    assert_eq!(replayed.snapshot(), Phase::Replayed);
    let (submission, mut missing) = jobs.start(&k, "b", "exit", &[]).await.unwrap().observed();
    let (handle, run) = live(submission);
    assert!(run.await.is_err());
    assert_eq!(handle.snapshot().outcome, Outcome::Unknown);
    assert_eq!(missing.changed().await, Ok(Phase::CheckReceipt));
    assert_eq!(missing.changed().await, Err(ChordError::Closed));
    assert_eq!(
        jobs.turn_evidence(&k, "b").unwrap().unwrap().outcome,
        turnforge_native::TurnOutcome::Unknown
    );
    assert_eq!(view.snapshot(), Phase::Completed);
    let _ = jobs.disconnect().await;
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn settings_precede_dispatch_and_replays_skip_them() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let db = cwd.join("db");
    let ledger = Harness::open(&db).unwrap();
    let k = key(cwd, "chat");
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("pi").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(&db).unwrap(),
        "pi".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    let bad = jobs
        .start_with_controls(&k, "1", "hi", &[], async |mut c| c.set_mode("plan").await)
        .await;
    assert!(matches!(
        bad,
        Err(Error::Client(ClientError::MethodNotFound))
    ));
    assert_eq!(ledger.status(&k, "1").unwrap(), None);
    assert!(jobs.active_turns().is_empty());
    let (h, run) = live(
        jobs.start_with_controls(&k, "1", "hi", &[], async |mut c| {
            assert!(c.model_ids().await?.contains(&"org/b".to_owned()));
            c.select_model("org/b").await?;
            c.set_thinking("high").await?;
            assert_eq!(c.command_names().await?.unwrap(), ["fixture"]);
            Ok(())
        })
        .await
        .unwrap(),
    );
    let id = h.snapshot().session_id;
    assert_eq!(ledger.status(&k, "1").unwrap(), Some(State::Opening));
    let caps = jobs.capabilities(&id).unwrap();
    assert_eq!(caps.model.as_deref(), Some("org/b"));
    assert_eq!(caps.thinking.as_deref(), Some("high"));
    run.await.unwrap();
    let replay = jobs
        .start_with_controls(&k, "1", "hi", &[], async |_| {
            panic!("must not configure a replay")
        })
        .await
        .unwrap();
    assert!(matches!(replay, Submission::Replay(_)));
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn only_the_selected_idle_acp_route_accepts_changes() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("group"), "").unwrap();
    let bin = program(false);
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("opencode").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(cwd.join("db")).unwrap(),
        "acp".into(),
        "owner".into(),
        Restore::Load,
        |_| {},
    )
    .unwrap();
    let a = key(cwd, "a");
    let b = key(cwd, "b");
    // The mock ACP server accepts cancellation only on the first session.
    let (mut ha, first) = live(jobs.start(&a, "same", "hold", &[]).await.unwrap());
    let busy = ha.snapshot().session_id;
    let (hb, second) = live(jobs.start(&b, "same", "hi", &[]).await.unwrap());
    second.await.unwrap();
    let idle = hb.snapshot().session_id;
    let (result, ()) = tokio::join!(first, async {
        active(&mut ha).await;
        assert_eq!(
            jobs.controls(&busy).set_config_option("llm", "b").await,
            Err(ClientError::SessionAlreadyOpen)
        );
        jobs.controls(&idle)
            .set_config_option("llm", "b")
            .await
            .unwrap();
        assert_eq!(
            jobs.capabilities(&idle).unwrap().model.as_deref(),
            Some("b")
        );
        assert_eq!(
            jobs.capabilities(&busy).unwrap().model.as_deref(),
            Some("a")
        );
        assert!(ha.cancel());
    });
    assert!(matches!(result, Err(Error::Client(ClientError::Cancelled))));
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn group_shutdown_signals_once_and_settles_each_receipt_independently() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let db = cwd.join("db");
    let ledger = Harness::open(&db).unwrap();
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("codex").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(&db).unwrap(),
        "codex".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    let a = key(cwd, "a");
    let b = key(cwd, "b");
    let (mut ha, first) = live(jobs.start(&a, "same", "hold", &[]).await.unwrap());
    let (mut hb, second) = live(jobs.start(&b, "same", "hold", &[]).await.unwrap());
    assert_eq!(jobs.active_turns().len(), 2);
    let (ra, rb, ()) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        tokio::join!(first, second, async {
            tokio::join!(active(&mut ha), active(&mut hb));
            assert_eq!(jobs.cancel_active(), 2);
            assert_eq!(jobs.cancel_active(), 0);
            for k in [&a, &b] {
                assert_eq!(ledger.status(k, "same").unwrap(), Some(State::Sent));
            }
        })
    })
    .await
    .unwrap();
    for (k, result) in [(&a, ra), (&b, rb)] {
        assert!(matches!(result, Err(Error::Client(ClientError::Cancelled))));
        assert_eq!(ledger.status(k, "same").unwrap(), Some(State::Cancelled));
        assert_eq!(
            jobs.turn_evidence(k, "same").unwrap().unwrap().outcome,
            turnforge_native::TurnOutcome::Cancelled
        );
    }
    assert!(jobs.active_turns().is_empty());
    let (_, next) = live(jobs.start(&a, "next", "next", &[]).await.unwrap());
    next.await.unwrap();
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn explicit_head_shares_fifo_claims_and_blocks_resends_after_loss() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let db = cwd.join("db");
    let mut ledger = Harness::open(&db).unwrap();
    let k = key(cwd, "queue");
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("codex").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(&db).unwrap(),
        "profile".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    for (request, input) in [("a", "one"), ("b", "exit"), ("c", "never")] {
        ledger.enqueue(&k, "profile", request, input).unwrap();
    }
    assert!(matches!(
        jobs.start_next(&k, "b").await,
        Err(Error::QueueChanged)
    ));
    assert!(!cwd.join("log").exists());
    assert!(matches!(
        jobs.start(&k, "other", "skip", &[]).await,
        Err(Error::Ledger(turnforge_native::Error::Pending))
    ));
    let (h, unsent) = live(jobs.start_next(&k, "a").await.unwrap());
    assert_eq!(ledger.status(&k, "a").unwrap(), Some(State::Opening));
    assert!(matches!(
        ledger.claim_next(&k, "profile"),
        Err(turnforge_native::Error::Pending)
    ));
    drop(unsent);
    assert_eq!(ledger.status(&k, "a").unwrap(), Some(State::Queued));
    jobs.release(&h.snapshot().session_id).await.unwrap();
    let (_, run) = live(jobs.start_next(&k, "a").await.unwrap());
    run.await.unwrap();
    assert_eq!(ledger.history(&k).unwrap()[0].input, "one");
    assert!(matches!(
        jobs.start_next(&k, "a").await,
        Err(Error::QueueChanged)
    ));
    let (_, run) = live(jobs.start_next(&k, "b").await.unwrap());
    assert!(run.await.is_err());
    assert_eq!(ledger.status(&k, "b").unwrap(), Some(State::Sent));
    assert!(matches!(
        jobs.start_next(&k, "c").await,
        Err(Error::Ledger(turnforge_native::Error::Pending))
    ));
    assert_eq!(ledger.status(&k, "c").unwrap(), Some(State::Queued));
    assert_eq!(
        fs::read_to_string(cwd.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        2
    );
    let _ = jobs.disconnect().await;
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn queued_media_preflight_and_failed_settings_keep_the_original_head() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let db = cwd.join("db");
    let mut ledger = Harness::open(&db).unwrap();
    let k = key(cwd, "media");
    let wav =
        turnforge_native::Attachment::audio("audio/wav", b"RIFF\x04\0\0\0WAVE".to_vec()).unwrap();
    ledger
        .enqueue_with_images(&k, "pi", "media", "listen", std::slice::from_ref(&wav))
        .unwrap();
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("pi").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(&db).unwrap(),
        "pi".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    assert!(matches!(
        jobs.start_next_with_controls(&k, "media", async |mut route| route.set_mode("plan").await)
            .await,
        Err(Error::Client(ClientError::MethodNotFound))
    ));
    assert!(matches!(
        jobs.start_next(&k, "media").await,
        Err(Error::Client(ClientError::UnsupportedBlock("audio")))
    ));
    let claim = ledger.claim_next(&k, "pi").unwrap().unwrap();
    assert_eq!(claim.images[0].bytes(), wav.bytes());
    assert_eq!(claim.input, "listen");
    ledger.cancel_open(&claim.ticket).unwrap();
    jobs.disconnect().await.unwrap();
}

#[cfg(feature = "codex-reconcile")]
#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn restart_checks_only_the_bound_turn_without_closing_or_resending_it() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let db = cwd.join("db");
    let mut ledger = Harness::open(&db).unwrap();
    let k = key(cwd, "chat");
    ledger.enqueue(&k, "profile", "lost", "hold").unwrap();
    let open = |profile: &str| {
        TrackedGroup::new(
            Launch::new(lookup("codex").unwrap(), &bin)
                .sessions(cwd)
                .unwrap(),
            Harness::open(&db).unwrap(),
            profile.into(),
            "owner".into(),
            Restore::Resume,
            |_| {},
        )
        .unwrap()
        .with_codex_recovery()
    };
    let mut jobs = open("profile");
    let (mut h, mut run) = live(jobs.start_next(&k, "lost").await.unwrap());
    tokio::select! {
        _ = active(&mut h) => (),
        reply = &mut run => panic!("unexpected reply {reply:?}"),
    }
    assert!(matches!(
        jobs.inspect_pending(&k, "lost").await,
        Err(Error::Client(ClientError::SessionAlreadyOpen))
    ));
    let other = key(cwd, "other-thread");
    let (mut h2, mut run2) = live(jobs.start(&other, "lost", "hold", &[]).await.unwrap());
    tokio::select! {
        _ = active(&mut h2) => (),
        reply = &mut run2 => panic!("unexpected reply {reply:?}"),
    }
    assert_ne!(h.snapshot().session_id, h2.snapshot().session_id);
    assert_eq!(h.snapshot().turn_id, h2.snapshot().turn_id);
    drop(run2);
    drop(run);
    assert_eq!(h.snapshot().outcome, Outcome::Unknown);
    jobs.disconnect().await.unwrap();

    let mut wrong = open("wrong");
    assert!(wrong.pending_turns(Channel::Topic).unwrap().is_empty());
    assert!(matches!(
        wrong.inspect_pending(&k, "lost").await,
        Err(Error::Ledger(turnforge_native::Error::RuntimeMismatch))
    ));
    wrong.disconnect().await.unwrap();
    let mut restored = open("profile");
    let pending = restored.pending_turns(Channel::Topic).unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending[0].durable && !pending[1].durable);
    assert!(pending.iter().all(|p| p.has_checkpoint && p.dispatched));
    for interrupted in [&k, &other] {
        let saved = restored
            .turn_evidence(interrupted, "lost")
            .unwrap()
            .expect("dropped active turn must retain observed progress");
        assert_eq!(saved.outcome, turnforge_native::TurnOutcome::Unknown);
        assert!(saved.running);
    }
    assert!(
        restored
            .inspect_pending(&k, "other")
            .await
            .unwrap()
            .is_none()
    );
    let record = restored.inspect_pending(&k, "lost").await.unwrap().unwrap();
    assert_eq!(Some(record.id), h.snapshot().turn_id);
    assert_eq!(record.status, "completed");
    let second = restored
        .inspect_pending(&other, "lost")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.status, "interrupted");
    assert_eq!(ledger.status(&other, "lost").unwrap(), Some(State::Sent));
    assert_eq!(ledger.status(&k, "lost").unwrap(), Some(State::Sent));
    assert!(ledger.history(&k).unwrap().is_empty());
    assert!(matches!(
        restored.start(&k, "new", "retry", &[]).await,
        Err(Error::Ledger(turnforge_native::Error::Pending))
    ));
    restored.disconnect().await.unwrap();
    let log = fs::read_to_string(cwd.join("log")).unwrap();
    assert_eq!(log.matches("thread/start").count(), 2);
    assert_eq!(log.matches("thread/resume").count(), 2);
    assert_eq!(log.matches("turn/start").count(), 2);
    assert!(log.contains("thread/turns/list"));
    assert!(!log.contains("thread/read"));
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn desktop_media_replays_across_connection_modes_without_storing_input_bytes() {
    use turnforge_native::{
        Attachment,
        native::{Agent, Scope, Stop, Submission as Input, codex},
    };
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "media").unwrap();
    let bin = program(true);
    let db = cwd.join("db");
    let k = key(cwd, "image");
    let agent = || {
        let mut c = codex::Config::default();
        c.program = bin.clone();
        Agent::codex(Scope::Account("test"), c).unwrap()
    };
    let input = |suffix: &[u8]| Input::Media {
        text: "read".into(),
        attachment: Attachment::new(
            "image/png",
            [b"\x89PNG\r\n\x1a\n".as_slice(), suffix].concat(),
        )
        .unwrap(),
    };
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("codex").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(&db).unwrap(),
        agent().profile().to_owned(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    let (_, run) = live(jobs.start_submission(&k, "a", input(&[])).await.unwrap());
    let output = run.await.unwrap().output;
    assert!(output.contains("iVBORw0KGgo="));
    let history = Harness::open(&db).unwrap().history(&k).unwrap();
    assert!(history[0].images.is_empty() && history[0].input.contains("image/png"));
    assert!(!history[0].input.contains("iVBORw0KGgo="));
    let replay = agent()
        .start(
            move || Harness::open(db),
            k.clone(),
            "a".into(),
            input(&[]),
            |_| {},
        )
        .unwrap()
        .finish()
        .await;
    let replay = replay.unwrap();
    assert_eq!(replay.stop, Stop::Replay);
    assert_eq!(replay.output, output);
    assert!(matches!(
        jobs.start_submission(&k, "a", input(&[1])).await,
        Err(Error::Ledger(turnforge_native::Error::Conflict))
    ));
    jobs.disconnect().await.unwrap();
    assert_eq!(
        fs::read_to_string(cwd.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        1
    );
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn abandoned_preflight_releases_only_the_new_unbound_route() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let db = cwd.join("db");
    let k = key(cwd, "topic");
    let group = Launch::new(lookup("pi").unwrap(), &bin)
        .sessions(cwd)
        .unwrap();
    let mut jobs = TrackedGroup::new(
        group,
        Harness::open(&db).unwrap(),
        "pi".into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut opening =
        Box::pin(
            jobs.start_with_controls(&k, "abandoned", "never", &[], async move |_| {
                tx.send(()).unwrap();
                std::future::pending().await
            }),
        );
    tokio::select! {
        result = &mut opening => panic!("unexpected return {:?}",result.err()),
        ready = rx => ready.unwrap(),
    }
    drop(opening);
    assert_eq!(
        Harness::open(&db).unwrap().status(&k, "abandoned").unwrap(),
        None
    );
    // A new Pi process returns the same ID. Leaking the previous route blocks this turn.
    let (_, run) = live(jobs.start(&k, "retry", "hi", &[]).await.unwrap());
    run.await.unwrap();
    jobs.disconnect().await.unwrap();
}

// Use a new harness per group, including when two routes share one test peer.
fn jobs<'a>(
    name: &str,
    bin: &'a Path,
    cwd: &Path,
) -> TrackedGroup<'a, turnforge_native::SqliteStore> {
    let group = Launch::new(lookup(name).unwrap(), bin)
        .sessions(cwd)
        .unwrap();
    TrackedGroup::new(
        group,
        Harness::open(cwd.join("db")).unwrap(),
        name.into(),
        "owner".into(),
        Restore::Resume,
        |_| {},
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn parallel_codex_reviews_and_children_follow_the_owning_route() {
    use turnforge_native::native::{Decision, Interaction};
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "group").unwrap();
    let bin = program(true);
    let group = jobs("codex", &bin, cwd)
        .with_codex_interactions(Default::default, |r| {
            let Interaction::Approval {
                can_allow,
                can_reject,
                reply,
                ..
            } = r.card
            else {
                panic!()
            };
            assert!(can_allow && can_reject);
            let answer = match (r.session_id.0.as_ref(), r.request.as_str()) {
                ("c1", "left") => Decision::RejectOnce,
                ("c2", "right") => Decision::AllowOnce,
                _ => panic!("cross-route approval"),
            };
            assert!(reply.send(answer).is_ok());
        })
        .unwrap();
    #[cfg(feature = "native-events")]
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(feature = "native-events")]
    let mut group = group.with_native_events(move |key, request, event| {
        let sid = event.session_id;
        let expected = match sid {
            "c1" => ("a", "left"),
            "c2" => ("b", "right"),
            _ => panic!("foreign session"),
        };
        assert_eq!((key.parts()[3], request), expected);
        let kind = match event.payload {
            NativePayload::Finished { execution, result } => {
                assert_eq!(execution.outcome, Outcome::Completed);
                assert!(result.is_ok());
                "finished"
            }
            NativePayload::Activity(SessionEvent::Child { .. }) => "child",
            NativePayload::CodexDetail(_) => "detail",
            NativePayload::Tool(_) => "tool",
            _ => return,
        };
        assert_eq!(event.turn_id, Some("same-turn"));
        tx.send((expected.1, kind)).unwrap();
    });
    #[cfg(not(feature = "native-events"))]
    let mut group = group;
    let (a, left) = live(
        group
            .start(&key(cwd, "a"), "left", "pair", &[])
            .await
            .unwrap(),
    );
    let (b, right) = live(
        group
            .start(&key(cwd, "b"), "right", "pair", &[])
            .await
            .unwrap(),
    );
    let (left, right) = tokio::join!(left, right);
    assert_eq!(left.unwrap().output, "c1decline");
    assert_eq!(right.unwrap().output, "c2accept");
    #[cfg(feature = "native-events")]
    {
        let events = rx.try_iter().collect::<Vec<_>>();
        for request in ["left", "right"] {
            assert_eq!(
                events
                    .iter()
                    .filter(|e| **e == (request, "finished"))
                    .count(),
                1
            );
            assert!(events.contains(&(request, "detail")));
        }
        assert!(events.contains(&("left", "child")));
        assert!(events.contains(&("left", "tool")));
        assert!(!events.contains(&("right", "child")));
    }
    assert_eq!(
        group.children(&a.snapshot().session_id).unwrap()[0].id,
        "child"
    );
    assert!(group.children(&b.snapshot().session_id).unwrap().is_empty());
    group.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn withdrawn_claude_approval_cannot_answer_the_next_request() {
    use turnforge_native::native::{Decision, Interaction, Stop};
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let k = key(cwd, "chat");
    let bin = program(false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut group = jobs("claude", &bin, cwd)
        .with_claude_interactions(
            || NativeTools::new(&["Read"]).unwrap(),
            move |r| {
                let Interaction::Approval { title, reply, .. } = r.card else {
                    panic!()
                };
                assert_eq!(title, "Read");
                if r.request == "old" {
                    tx.send((r.session_id, reply)).unwrap();
                } else {
                    assert_eq!(r.request, "new");
                    assert!(reply.send(Decision::AllowOnce).is_ok());
                }
            },
        )
        .unwrap();
    let (h, run) = live(group.start(&k, "old", "rescinded", &[]).await.unwrap());
    let old = run.await.unwrap();
    assert_eq!(old.stop, Stop::EndTurn);
    assert_eq!(old.output, "withdrawn");
    let (_, run) = live(group.start(&k, "new", "read", &[]).await.unwrap());
    // The CLI can withdraw before the review future is first polled.
    if let Ok((id, late)) = rx.try_recv() {
        assert_eq!(id, h.snapshot().session_id);
        assert!(late.send(Decision::AllowOnce).is_err());
    }
    assert_eq!(run.await.unwrap().output, "approved");
    group.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn queued_native_turns_keep_usage_and_normalized_stop_without_redelivery() {
    use turnforge_native::native::Stop;
    for name in ["claude", "pi"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let bin = program(false);
        let k = key(cwd, "topic");
        let mut db = Harness::open(cwd.join("db")).unwrap();
        db.enqueue(&k, name, "first", "hi").unwrap();
        let mut group = jobs(name, &bin, cwd).with_stop_note(|stop| format!("limit={stop:?}"));
        let (_, run) = live(group.start_next(&k, "first").await.unwrap());
        let receipt = run.await.unwrap();
        assert_eq!(receipt.stop, Stop::MaxTokens);
        assert!(receipt.output.ends_with("> TurnForge · limit=MaxTokens"));
        let turn = measurements(&receipt.report.usage)
            .find(|(scope, _)| *scope == UsageScope::Turn)
            .unwrap()
            .1;
        assert_eq!(
            (turn.total_tokens, turn.cached_read_tokens),
            (Some(9), Some(3))
        );
        assert_eq!(
            group.turn_evidence(&k, "first").unwrap().unwrap().outcome,
            turnforge_native::TurnOutcome::Completed
        );
        group.disconnect().await.unwrap();
        let mut reopened = jobs(name, &bin, cwd);
        assert!(
            matches!(reopened.start(&k,"first","hi",&[]).await.unwrap(),Submission::Replay(s) if s == receipt.output)
        );
        assert!(matches!(
            reopened.start_next(&k, "first").await,
            Err(Error::QueueChanged)
        ));
        reopened.disconnect().await.unwrap();
    }
}

#[cfg(feature = "runtime-events")]
#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn claude_tasks_and_interrupt_evidence_are_independent_across_routes() {
    use turnforge_native::TurnOutcome;
    for (reason, outcome, state) in [
        ("aborted_tools", TurnOutcome::Cancelled, State::Cancelled),
        ("missing-ack", TurnOutcome::CancelUnconfirmed, State::Sent),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        fs::write(cwd.join("terminal-reason"), reason).unwrap();
        let bin = program(false);
        let mut group = jobs("claude", &bin, cwd);
        let k = key(cwd, "a");
        let (mut a, run) = live(group.start(&k, "request", "hold-tasks", &[]).await.unwrap());
        let id = a.snapshot().session_id;
        let mut events = group.subscribe(&id).unwrap();
        let (result, ()) = tokio::join!(run, async {
            active(&mut a).await;
            let (b, other) = live(
                group
                    .start(&key(cwd, "b"), "request", "tasks", &[])
                    .await
                    .unwrap(),
            );
            let second = b.snapshot().session_id;
            assert!(group.tasks(&second).unwrap().is_empty());
            other.await.unwrap();
            group.controls(&second).set_thinking("4096").await.unwrap();
            assert_eq!(
                group.tasks(&second).unwrap()[0].status.as_deref(),
                Some("completed")
            );
            let task = group.tasks(&id).unwrap().pop().unwrap();
            assert_eq!(task.status.as_deref(), Some("running"));
            assert_eq!(task.run_id.as_deref(), Some("002"));
            let mut seen = false;
            while let Ok(event) = events.try_recv() {
                assert!(!format!("{event:?}").contains("secret"));
                if let SessionEvent::Task(activity) = event {
                    assert_eq!(activity.task_id, task.task_id);
                    seen = true;
                }
            }
            assert!(seen);
            assert!(a.cancel());
        });
        assert!(result.is_err());
        assert_eq!(
            group.turn_evidence(&k, "request").unwrap().unwrap().outcome,
            outcome
        );
        assert_eq!(
            Harness::open(cwd.join("db"))
                .unwrap()
                .status(&k, "request")
                .unwrap(),
            Some(state)
        );
        let pending = group.pending_turns(Channel::Topic).unwrap();
        assert_eq!(
            pending.len(),
            usize::from(outcome == TurnOutcome::CancelUnconfirmed)
        );
        if outcome == TurnOutcome::CancelUnconfirmed {
            assert_eq!(pending[0].evidence.unwrap().outcome, outcome);
            assert!(matches!(
                group.start(&k, "next", "never", &[]).await,
                Err(Error::Ledger(turnforge_native::Error::Pending))
            ));
        }
        group.release(&id).await.unwrap();
        assert_eq!(group.tasks(&id), Err(ClientError::ResourceNotFound));
        group.disconnect().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn cancelling_a_visible_review_dismisses_the_reply_channel() {
    use turnforge_native::native::{Decision, Interaction};
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("terminal-reason"), "aborted_tools").unwrap();
    let bin = program(false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut group = jobs("claude", &bin, cwd)
        .with_claude_interactions(
            || NativeTools::new(&["Read"]).unwrap(),
            move |r| {
                let Interaction::Approval { reply, .. } = r.card else {
                    panic!()
                };
                tx.send(reply).unwrap();
            },
        )
        .unwrap();
    let submission = group
        .start(&key(cwd, "a"), "read", "read", &[])
        .await
        .unwrap();
    #[cfg(feature = "chord")]
    use turnforge_native::native::Phase;
    #[cfg(feature = "chord")]
    let (submission, first) = submission.observed();
    #[cfg(feature = "chord")]
    let second = first.clone();
    let (h, run) = live(submission);
    let (result, late) = tokio::join!(run, async {
        let reply = tokio::time::timeout(std::time::Duration::from_secs(6), rx.recv())
            .await
            .unwrap()
            .unwrap();
        #[cfg(feature = "chord")]
        for view in [&first, &second] {
            assert_eq!(view.snapshot(), Phase::WaitingForApproval);
        }
        assert!(h.cancel());
        reply
    });
    assert!(result.is_err());
    #[cfg(feature = "chord")]
    for view in [&first, &second] {
        let phase = if h.snapshot().outcome == Outcome::Cancelled {
            Phase::Cancelled
        } else {
            Phase::CheckReceipt
        };
        assert_eq!(view.snapshot(), phase);
        assert!(view.subscribe().is_err());
    }
    assert!(late.send(Decision::AllowOnce).is_err());
    group.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn codex_questions_and_forms_share_only_the_correct_route() {
    use turnforge_native::native::{Interaction, codex};
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "plan").unwrap();
    let bin = program(true);
    let k = key(cwd, "forms");
    let mut group = jobs("codex", &bin, cwd)
        .with_codex_interactions(
            || {
                let mut config = codex::Config::default();
                config.effort = Some("high".into());
                config.collaboration_mode = Some(codex::CollaborationMode::Plan);
                config
            },
            |r| match r.card {
                Interaction::Questions(q, reply) => {
                    assert_eq!(r.request, "valid");
                    assert_eq!(q.thread_id, r.session_id.to_string());
                    assert!(
                        reply
                            .send([("lang".into(), vec!["Japanese".into()])].into())
                            .is_ok()
                    );
                }
                Interaction::McpForm(f, reply) => {
                    assert_eq!(r.request, "form");
                    assert_eq!(f.thread_id, r.session_id.to_string());
                    assert!(
                        reply
                            .send(codex::FormAnswer::Submit(
                                [("n".into(), codex::Field::Integer(17))].into()
                            ))
                            .is_ok()
                    );
                }
                _ => panic!(),
            },
        )
        .unwrap();
    for (prompt, expected) in [("valid", "Japanese"), ("form", "accept")] {
        let submission = group.start(&k, prompt, prompt, &[]).await.unwrap();
        #[cfg(feature = "chord")]
        let (submission, phases) = submission.observed();
        #[cfg(feature = "chord")]
        let mut changes = phases.subscribe().unwrap();
        let (_, run) = live(submission);
        assert!(run.into_boxed().await.unwrap().output.contains(expected));
        #[cfg(feature = "chord")]
        {
            use turnforge_native::native::Phase;
            assert!(
                std::iter::from_fn(|| changes.try_recv().ok()).any(|p| p == Phase::WaitingForInput)
            );
            assert_eq!(phases.snapshot(), Phase::Completed);
        }
    }
    group.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn refusal_and_no_text_are_distinct_terminal_receipts() {
    use turnforge_native::native::Stop;
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("allow-compact"), "").unwrap();
    let bin = program(false);
    let k = key(cwd, "stop");
    let mut group = jobs("claude", &bin, cwd);
    for (request, text, stop) in [
        ("a", "/compact refuse", Stop::Refusal),
        ("b", "/compact", Stop::NoText),
    ] {
        let (_, run) = live(group.start(&k, request, text, &[]).await.unwrap());
        let receipt = run.await.unwrap();
        assert_eq!(receipt.stop, stop);
        assert!(
            matches!(group.start(&k,request,text,&[]).await.unwrap(),Submission::Replay(output) if output==receipt.output)
        );
    }
    group.disconnect().await.unwrap();
}

#[cfg(feature = "runtime-events")]
#[tokio::test]
#[ignore = "requires runtime-test-agent and codex-test-server"]
async fn private_file_snapshots_are_opt_in_and_excluded_from_receipts() {
    use turnforge_native::native::{ToolEvent, codex, stdio};
    for name in ["opencode", "codex"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        fs::write(cwd.join("mode"), "normal").unwrap();
        let bin = program(name == "codex");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (tools, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let group = Launch::new(lookup(name).unwrap(), &bin)
            .sessions(cwd)
            .unwrap();
        let mut group = TrackedGroup::new(
            group,
            Harness::open(cwd.join("db")).unwrap(),
            name.into(),
            "owner".into(),
            Restore::Resume,
            move |n| {
                if let Some(event) = ToolEvent::from_update(&n.update) {
                    assert!(!format!("{event:?}").contains("secret"));
                    tools.send(event.id).unwrap();
                }
            },
        )
        .unwrap();
        let text = if name == "opencode" {
            group = group
                .with_acp_interactions(
                    move || {
                        let tx = tx.clone();
                        (
                            Default::default(),
                            stdio::ClientServices::default().on_tool_diffs(move |s| {
                                tx.send((
                                    s.session_id.to_string(),
                                    s.tool_call_id.to_string(),
                                    s.diffs.len(),
                                ))
                                .unwrap();
                            }),
                        )
                    },
                    |_| panic!(),
                )
                .unwrap();
            "patch"
        } else {
            group = group
                .with_codex_interactions(
                    move || {
                        let tx = tx.clone();
                        codex::Config::default().with_turn_details(move |d| {
                            if let codex::Detail::FileChanges { item_id, changes } = d.detail {
                                tx.send((d.thread_id.into(), item_id.into(), changes.len()))
                                    .unwrap();
                            }
                        })
                    },
                    |_| panic!(),
                )
                .unwrap();
            "details"
        };
        let (h, run) = live(
            group
                .start(&key(cwd, "review"), "request", text, &[])
                .await
                .unwrap(),
        );
        let id = h.snapshot().session_id;
        let receipt = run.await.unwrap();
        assert!(!receipt.output.contains("private"));
        assert!(!receipt.output.contains("secret"));
        let mut sizes = Vec::new();
        while let Ok((session, tool, n)) = rx.try_recv() {
            assert_eq!(session, id.to_string());
            assert_eq!(tool, "edit");
            sizes.push(n);
        }
        if name == "opencode" {
            assert_eq!(calls.try_recv().unwrap(), "edit");
            assert_eq!(sizes, [2, 0]);
        } else {
            assert_eq!(sizes, [2, 0, 1]);
        }
        group.disconnect().await.unwrap();
    }
}

#[cfg(all(feature = "chord", feature = "runtime-events"))]
#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn tool_metrics_are_per_turn_and_replays_have_no_new_samples() {
    use tokio::sync::broadcast::error::TryRecvError;
    let bin = program(false);
    for name in ["pi", "claude"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let k = key(cwd, "metrics");
        let mut group = jobs(name, &bin, cwd);
        for (request, failed) in [("activity", true), ("hi", false)] {
            let submission = group.start(&k, request, request, &[]).await.unwrap();
            let view = submission.metrics().unwrap();
            let second = view.clone();
            let mut events = view.subscribe().unwrap();
            let (submission, phases) = submission.observed();
            let (_, run) = live(submission);
            run.await.unwrap();
            assert_eq!(
                phases.snapshot(),
                turnforge_native::native::Phase::Completed
            );
            let sample = view.snapshot();
            assert_eq!(sample, second.snapshot());
            assert!(!format!("{sample:?}").contains("secret"));
            assert_eq!(sample.tools.observed, 1, "{name} {request}");
            assert_eq!(sample.tools.completed, u64::from(!failed));
            assert_eq!(sample.tools.failed, u64::from(failed));
            assert_eq!(sample.tools.timed, 1);
            let timing = events.try_recv().unwrap();
            assert_eq!(timing.failed, failed);
            assert_eq!(timing.elapsed_ms, sample.tools.elapsed_ms);
            assert!(matches!(events.try_recv(), Err(TryRecvError::Closed)));
            let replay = group.start(&k, request, request, &[]).await.unwrap();
            assert!(replay.metrics().is_none());
        }
        group.disconnect().await.unwrap();
    }
}

#[cfg(feature = "native-events")]
#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn private_payloads_follow_live_requests_only_and_are_never_counted_twice() {
    let bin = program(false);
    for name in ["opencode", "pi", "claude"] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let k = key(cwd, "chat");
        let text = if name == "opencode" {
            "patch"
        } else {
            "activity"
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut group = jobs(name, &bin, cwd).with_native_events(move |key, request, event| {
            assert_eq!((key.parts()[3], request), ("chat", "first"));
            match event.payload {
                NativePayload::Tool(tool) => {
                    let private_start = match tool.source {
                        ToolPayload::Acp(SessionUpdate::ToolCall(call)) => {
                            call.raw_input.as_ref().unwrap()["token"] == "secret"
                        }
                        ToolPayload::Pi(frame) => frame["args"]["private"] == "secret",
                        ToolPayload::Claude { block, .. } => block["input"]["secret"] == true,
                        _ => false,
                    };
                    if tool.start && private_start {
                        tx.send("private").unwrap();
                    }
                }
                NativePayload::Finished { execution, result } => {
                    assert_eq!(execution.outcome, Outcome::Completed);
                    assert!(result.is_ok());
                    tx.send("finished").unwrap();
                }
                _ => {}
            }
        });
        let first = group.start(&k, "first", text, &[]).await.unwrap();
        #[cfg(feature = "chord")]
        let metrics = first.metrics().unwrap();
        let (_, run) = live(first);
        let receipt = run.await.unwrap();
        assert!(!receipt.output.contains("secret"));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            ["private", "finished"],
            "{name}"
        );
        #[cfg(feature = "chord")]
        assert_eq!(metrics.snapshot().tools.observed, 1);
        let replay = group.start(&k, "first", text, &[]).await.unwrap();
        assert!(matches!(replay,Submission::Replay(output) if output==receipt.output));
        assert!(rx.try_recv().is_err());
        group.disconnect().await.unwrap();
    }
}
