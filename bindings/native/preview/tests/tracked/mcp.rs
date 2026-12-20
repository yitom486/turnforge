use super::*;
use turnforge_native::{
    CancellationToken, TurnOutcome,
    native::mcp::{HttpHeader, McpServer, McpServerHttp, McpServerStdio},
    tracked::McpConfig,
};

fn config(revocation: &CancellationToken) -> McpConfig {
    McpConfig {
        servers: vec![McpServer::Stdio(McpServerStdio::new("math", "fixture"))],
        required_tools: vec![("math".into(), "add".into())],
        revocation: revocation.clone(),
    }
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn acp_discovery_and_revocation_stay_on_their_route() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let a = key(cwd, "a");
    let b = key(cwd, "b");
    let token = CancellationToken::default();
    let left = token.clone();
    let mut group = jobs("opencode", &bin, cwd)
        .with_mcp(move |k| {
            Ok(if k.parts()[3] == "a" {
                config(&left)
            } else {
                config(&Default::default())
            })
        })
        .unwrap();
    let mut links = Vec::new();
    let mut monitors = Vec::new();
    for k in [&a, &b] {
        let (_, run) = live(
            group
                .start_with_controls(k, "first", "hi", &[], async |mut route| {
                    let m = route.monitor_mcp("math").await?;
                    links.push(m.discovered_tools(&["add"])?);
                    monitors.push((route.session_id().clone(), m));
                    Ok(())
                })
                .await
                .unwrap(),
        );
        run.await.unwrap();
    }
    let mut db = Harness::open(cwd.join("db")).unwrap();
    db.enqueue(&a, "opencode", "second", "hi").unwrap();
    links[0].replace_tools(&["subtract"]).unwrap();
    assert!(matches!(
        group.start_next(&a, "second").await,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    assert_eq!(db.status(&a, "second").unwrap(), Some(State::Queued));
    links[0].replace_tools(&["add"]).unwrap();
    let (h, run) = live(group.start_next(&a, "second").await.unwrap());
    token.cancel();
    assert!(!monitors[0].1.is_ready());
    assert!(matches!(
        run.await,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    assert_eq!(h.snapshot().outcome, Outcome::NotSent);
    assert_eq!(db.status(&a, "second").unwrap(), Some(State::Queued));
    links[0].replace_tools(&["add"]).unwrap();
    assert!(matches!(
        group.start_next(&a, "second").await,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    assert!(monitors[1].1.is_ready());
    group.controls(&monitors[1].0).ensure_mcp().await.unwrap();
    let (_, run) = live(group.start(&b, "second", "hi", &[]).await.unwrap());
    run.await.unwrap();
    group.release(&monitors[1].0).await.unwrap();
    assert!(!monitors[1].1.is_ready());
    group.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn acp_load_requires_fresh_discovery_and_replay_avoids_resolving_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let k = key(cwd, "a");
    let opens = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = opens.clone();
    let mut jobs = TrackedGroup::new(
        Launch::new(lookup("opencode").unwrap(), &bin)
            .sessions(cwd)
            .unwrap(),
        Harness::open(cwd.join("db")).unwrap(),
        "opencode".into(),
        "owner".into(),
        Restore::Load,
        |_| {},
    )
    .unwrap()
    .with_mcp(move |_| {
        seen.set(seen.get() + 1);
        Ok(config(&Default::default()))
    })
    .unwrap();
    let mut links = Vec::new();
    let (h, run) = live(
        jobs.start_with_controls(&k, "a", "hi", &[], async |mut r| {
            links.push(r.monitor_mcp("math").await?.discovered_tools(&["add"])?);
            Ok(())
        })
        .await
        .unwrap(),
    );
    run.await.unwrap();
    let id = h.snapshot().session_id;
    jobs.release(&id).await.unwrap();
    assert!(matches!(
        jobs.start(&k, "a", "hi", &[]).await.unwrap(),
        Submission::Replay(_)
    ));
    assert_eq!(opens.get(), 1);
    let result = jobs
        .start_with_controls(&k, "b", "hi", &[], async |mut r| {
            assert_eq!(r.session_id(), &id);
            links.push(
                r.monitor_mcp("math")
                    .await?
                    .discovered_tools(&["subtract"])?,
            );
            Ok(())
        })
        .await;
    assert!(matches!(
        result,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    assert_eq!(opens.get(), 2);
    assert!(jobs.turn_evidence(&k, "b").unwrap().is_none());
    links[1].replace_tools(&["add"]).unwrap();
    let (_, run) = live(jobs.start(&k, "b", "hi", &[]).await.unwrap());
    run.await.unwrap();
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn codex_native_discovery_rechecks_the_bound_thread_before_claim_settlement() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("mode"), "health").unwrap();
    let bin = program(true);
    let k = key(cwd, "a");
    let mut jobs = jobs("codex", &bin, cwd)
        .with_mcp(|_| Ok(config(&Default::default())))
        .unwrap();
    let (_, run) = live(
        jobs.start_with_controls(&k, "a", "hi", &[], async |mut r| {
            assert!(matches!(
                r.monitor_mcp("math").await,
                Err(ClientError::MethodNotFound)
            ));
            Ok(())
        })
        .await
        .unwrap(),
    );
    run.await.unwrap();
    let mut db = Harness::open(cwd.join("db")).unwrap();
    db.enqueue(&k, "codex", "b", "hi").unwrap();
    assert!(matches!(
        jobs.start_next(&k, "b").await,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    assert_eq!(db.status(&k, "b").unwrap(), Some(State::Queued));
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent with native Claude MCP"]
async fn claude_auth_and_late_catalog_loss_are_never_treated_as_completed() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let k = key(cwd, "a");
    let mode = cwd.join("mcp-mode");
    let mut jobs = jobs("claude", &bin, cwd)
        .with_mcp(|_| Ok(claude_config(&Default::default())))
        .unwrap();
    let db = Harness::open(cwd.join("db")).unwrap();
    fs::write(&mode, "login").unwrap();
    assert!(matches!(
        jobs.start(&k, "a", "hi", &[]).await,
        Err(Error::Client(ClientError::AuthenticationRequired))
    ));
    assert_eq!(db.status(&k, "a").unwrap(), None);
    fs::write(&mode, "ok").unwrap();
    let (h, run) = live(jobs.start(&k, "a", "hi", &[]).await.unwrap());
    fs::write(&mode, "missing").unwrap();
    assert!(matches!(
        run.await,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    assert_eq!(h.snapshot().outcome, Outcome::NotSent);
    assert_eq!(
        jobs.turn_evidence(&k, "a").unwrap().unwrap().outcome,
        TurnOutcome::NotSent
    );
    assert_eq!(db.status(&k, "a").unwrap(), Some(State::Abandoned));
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn pi_rejects_descriptors_without_silently_starting_an_unrestricted_turn() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let k = key(cwd, "a");
    let mut jobs = jobs("pi", &bin, cwd)
        .with_mcp(|_| Ok(config(&Default::default())))
        .unwrap();
    assert!(matches!(
        jobs.start(&k, "a", "hi", &[]).await,
        Err(Error::Client(ClientError::UnsupportedMcp))
    ));
    assert_eq!(
        Harness::open(cwd.join("db"))
            .unwrap()
            .status(&k, "a")
            .unwrap(),
        None
    );
    jobs.disconnect().await.unwrap();
}

fn claude_config(revocation: &CancellationToken) -> McpConfig {
    McpConfig {
        servers: vec![McpServer::Http(
            McpServerHttp::new("math", "https://example.test/mcp")
                .headers(vec![HttpHeader::new("Authorization", "fixture-secret")]),
        )],
        ..config(revocation)
    }
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn revocation_wakes_discovery_wait_and_cancels_only_live_work() {
    use std::time::Duration;
    for waiting in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let bin = program(false);
        let k = key(cwd, "a");
        let revoke = CancellationToken::default();
        let token = revoke.clone();
        let mut jobs = jobs("opencode", &bin, cwd)
            .with_mcp(move |_| Ok(config(&token)))
            .unwrap();
        let db = Harness::open(cwd.join("db")).unwrap();
        let mut link = None;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let config = async |mut r: turnforge_native::tracked::RouteControls<'_, '_>| {
            let monitor = r.monitor_mcp("math").await?;
            if !waiting {
                link = Some(monitor.discovered_tools(&["add"])?);
            }
            tx.send(()).unwrap();
            Ok(())
        };
        let start = jobs.start_with_controls(&k, "a", "hold", &[], config);
        if waiting {
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(biased; start, async { rx.await.unwrap(); revoke.cancel(); })
            })
            .await
            .unwrap();
            assert!(matches!(
                result,
                Err(Error::Client(ClientError::McpUnavailable))
            ));
            assert_eq!(db.status(&k, "a").unwrap(), None);
        } else {
            let (mut h, run) = live(start.await.unwrap());
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(run, async {
                    active(&mut h).await;
                    revoke.cancel();
                })
            })
            .await
            .unwrap();
            assert!(result.is_err());
            assert_eq!(h.snapshot().outcome, Outcome::Cancelled);
            assert_eq!(db.status(&k, "a").unwrap(), Some(State::Cancelled));
        }
        jobs.disconnect().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn claude_scope_revocation_without_ack_keeps_the_turn_unresolved() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::write(cwd.join("terminal-reason"), "missing-ack").unwrap();
    let bin = program(false);
    let k = key(cwd, "a");
    let revoke = CancellationToken::default();
    let token = revoke.clone();
    let mut jobs = jobs("claude", &bin, cwd)
        .with_mcp(move |_| Ok(claude_config(&token)))
        .unwrap();
    let (mut h, run) = live(jobs.start(&k, "a", "hold", &[]).await.unwrap());
    let (result, ()) = tokio::join!(run, async {
        active(&mut h).await;
        revoke.cancel();
    });
    assert!(result.is_err());
    assert_eq!(
        jobs.turn_evidence(&k, "a").unwrap().unwrap().outcome,
        TurnOutcome::CancelUnconfirmed
    );
    assert!(matches!(
        jobs.start(&k, "next", "hi", &[]).await,
        Err(Error::Ledger(turnforge_native::Error::Pending))
    ));
    jobs.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn empty_service_list_does_not_invent_discovery_on_pi() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let bin = program(false);
    let k = key(cwd, "pi");
    let revoke = CancellationToken::default();
    let token = revoke.clone();
    let mut jobs = jobs("pi", &bin, cwd)
        .with_mcp(move |_| {
            Ok(McpConfig {
                revocation: token.clone(),
                ..Default::default()
            })
        })
        .unwrap();
    let (h, run) = live(jobs.start(&k, "first", "hi", &[]).await.unwrap());
    run.await.unwrap();
    assert_eq!(
        jobs.controls(&h.snapshot().session_id).ensure_mcp().await,
        Err(ClientError::UnsupportedMcp)
    );
    revoke.cancel();
    assert!(matches!(
        jobs.start(&k, "next", "hi", &[]).await,
        Err(Error::Client(ClientError::McpUnavailable))
    ));
    jobs.disconnect().await.unwrap();
}
