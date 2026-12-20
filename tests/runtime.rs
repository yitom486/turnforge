#![cfg(feature = "native")]
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use turnforge::{
    native::{Agent, ClientError, Scope},
    runtime::*,
};

#[test]
fn catalog_retains_missing_candidates_and_protocol_boundaries() {
    let catalog = discover().collect::<Vec<_>>();
    assert_eq!(catalog.len(), BUILTINS.len());
    for (entry, candidate) in catalog {
        assert!(candidate.is_none_or(|p| p.is_absolute()));
        assert_eq!(lookup(entry.id).unwrap().id, entry.id);
        for alias in entry.aliases {
            assert_eq!(lookup(alias).unwrap().id, entry.id);
        }
        let caps = entry.capabilities();
        assert_eq!(caps.get(Feature::Image).declared, Support::Unknown);
        assert!(!caps.get(Feature::NativeQueue).implemented);
    }
    assert!(lookup("claude-acp").is_none());
    assert!(lookup("/bin/agent").is_none());
    assert_eq!(lookup("cursor").unwrap().id, "cursor-cli");
    assert!(
        lookup("codex")
            .unwrap()
            .capabilities()
            .get(Feature::QueueList)
            .implemented
    );
    let custom = Runtime::standard_acp("my-cli", &["serve"]);
    assert!(custom.discover().is_none());
    assert_eq!(custom.dialect, Some(Dialect::Standard));
}

#[test]
fn new_profiles_do_not_take_over_legacy_or_custom_connections() {
    let program = std::env::current_exe().unwrap();
    let new = |account, id| Agent::builtin_acp(account, id, program.clone(), Default::default());
    let canonical = new("a", "cursor-cli").unwrap();
    assert_eq!(new("a", "cursor").unwrap().profile(), canonical.profile());
    assert_ne!(new("b", "cursor").unwrap().profile(), canonical.profile());
    for id in ["codex", "claude", "pi", "claude-acp", "not-a-command"] {
        assert!(new("a", id).is_err());
    }
    assert!(Agent::builtin_acp("a", "cursor", "agent".into(), Default::default()).is_err());
    let custom = |scope, id| {
        Agent::acp(
            scope,
            id,
            program.clone(),
            vec!["acp".into()],
            Default::default(),
        )
        .unwrap()
    };
    assert_ne!(
        custom(Scope::Account("a"), "cursor-cli").profile(),
        canonical.profile()
    );
    let old = custom(Scope::LegacyForgeDesk, "cursor");
    assert!(old.profile().starts_with("acp:cursor:"));
    assert_ne!(old.profile(), canonical.profile());
    assert!(
        custom(Scope::LegacyForgeDesk, "claude-acp")
            .profile()
            .starts_with("acp:claude-acp:")
    );
}

fn peer(name: &str) -> PathBuf {
    let root = PathBuf::from(
        std::env::var_os("TURNFORGE_RUNTIME_PEERS").expect("set TURNFORGE_RUNTIME_PEERS"),
    );
    root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

#[test]
#[cfg(feature = "sqlite")]
#[ignore = "requires runtime-test-agent"]
fn catalog_dialect_is_preserved_through_durable_dispatch_and_replay() {
    use turnforge::{
        Channel, Harness, Key,
        native::{Stop, Submission},
    };
    let dir = tempfile::tempdir().unwrap();
    let run = || {
        let db = dir.path().join("ledger");
        let key = Key::new(
            dir.path().to_str().unwrap(),
            "local",
            Channel::Topic,
            "chat",
        );
        Agent::builtin_acp(
            "a",
            "opencode",
            peer("runtime-test-agent"),
            Default::default(),
        )
        .unwrap()
        .start(
            move || Harness::open(db),
            key,
            "first".into(),
            Submission::Text("compact-markers".into()),
            |_| {},
        )
        .unwrap()
        .wait()
        .unwrap()
    };
    // OpenCode emits compaction progress using ordinary message chunks. Only
    // the declared dialect knows which chunks are not part of the answer.
    assert_eq!(run().output, "compact-markers");
    assert_eq!(run().stop, Stop::Replay);
}

fn setup(dir: &Path) {
    for (key, value) in [("mode", "group"), ("group", ""), ("confirm", "")] {
        fs::write(dir.join(key), value).unwrap();
    }
}

async fn active(h: &mut TurnHandle) {
    while !h.snapshot().running {
        h.changed().await.expect("ended before first activity");
    }
}

fn prompt(id: &SessionId, text: &str) -> PromptRequest {
    PromptRequest::new(id.clone(), vec![text.to_owned().into()])
}

#[tokio::test]
#[ignore = "requires runtime-test-agent and codex-test-server"]
async fn busy_actions_follow_the_live_route_and_never_enqueue() {
    for (name, steer) in [
        ("codex", Support::Unknown),
        ("pi", Support::Yes),
        ("opencode", Support::No),
        ("claude", Support::No),
    ] {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        let program = peer(if name == "codex" {
            "codex-test-server"
        } else {
            "runtime-test-agent"
        });
        let mut launch = Launch::new(lookup(name).unwrap(), &program);
        launch.limits.turn = Duration::from_secs(5);
        let mut group = launch.sessions(dir.path()).unwrap();
        let id = group
            .new_session(NewSessionRequest::new(dir.path()))
            .await
            .unwrap()
            .session_id;
        let idle = actions(&mut group, &id).unwrap();
        assert_eq!(idle.state, SessionState::Ready);
        assert_eq!(idle.cancel, Support::No);
        let (mut handle, run) = group.start_turn(prompt(&id, "hold")).unwrap();
        assert_eq!(handle.snapshot().delivery, Delivery::NotSent);
        assert_eq!(actions(&mut group, &id).unwrap().state, SessionState::Busy);
        let controls = async {
            active(&mut handle).await;
            let current = actions(&mut group, &id).unwrap();
            assert_eq!(
                current,
                Actions {
                    state: SessionState::Busy,
                    steer,
                    cancel: Support::Yes,
                    native_queue: Support::No
                },
                "{name}"
            );
            assert!(matches!(
                group.start_turn(prompt(&id, "duplicate")),
                Err(ClientError::SessionAlreadyOpen)
            ));
            if steer == Support::No {
                assert!(handle.cancel());
            } else {
                handle
                    .steer(if name == "pi" { "append" } else { "continue" })
                    .await
                    .unwrap();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(run, controls)
        })
        .await
        .unwrap();
        let evidence = handle.snapshot();
        assert!(!evidence.queued);
        if steer == Support::No {
            assert_eq!(result.err(), Some(ClientError::Cancelled));
            assert_eq!(evidence.outcome, Outcome::Cancelled);
        } else {
            assert_eq!(result.unwrap().execution.outcome, Outcome::Completed);
        }
        assert!(!handle.cancel());
        assert_ne!(actions(&mut group, &id).unwrap().state, SessionState::Busy);
        group.release(&id).await.unwrap();
        assert_eq!(
            actions(&mut group, &id).unwrap().state,
            SessionState::Missing
        );
        group.disconnect().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn lost_pi_turn_blocks_resend_but_dropping_before_poll_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let program = peer("runtime-test-agent");
    let mut group = Launch::new(lookup("pi").unwrap(), &program)
        .sessions(dir.path())
        .unwrap();
    let id = group
        .new_session(NewSessionRequest::new(dir.path()))
        .await
        .unwrap()
        .session_id;
    let (before, run) = group.start_turn(prompt(&id, "never sent")).unwrap();
    drop(run);
    assert_eq!(before.snapshot().outcome, Outcome::NotSent);
    assert_eq!(actions(&mut group, &id).unwrap().state, SessionState::Ready);
    let (mut handle, mut run) = group.start_turn(prompt(&id, "hold")).unwrap();
    tokio::select! {
        _ = active(&mut handle) => (),
        result = &mut run => panic!("unexpected terminal result {result:?}"),
        _ = tokio::time::sleep(Duration::from_secs(6)) => panic!("no activity"),
    }
    drop(run);
    assert_eq!(handle.snapshot().outcome, Outcome::Unknown);
    assert_eq!(
        actions(&mut group, &id).unwrap(),
        Actions {
            state: SessionState::Invalid,
            steer: Support::No,
            cancel: Support::No,
            native_queue: Support::No
        }
    );
    assert!(matches!(
        group.start_turn(prompt(&id, "resend")),
        Err(ClientError::SessionClosed)
    ));
    group.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires codex-test-server"]
async fn concurrent_turns_on_one_connection_keep_separate_controls_and_streams() {
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let program = peer("codex-test-server");
    let mut group = Launch::new(lookup("codex").unwrap(), &program)
        .sessions(dir.path())
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    group.on_update(move |note| {
        if let SessionUpdate::AgentMessageChunk(chunk) = note.update
            && let ContentBlock::Text(t) = chunk.content
        {
            sink.lock().unwrap().push((note.session_id, t.text));
        }
    });
    // This peer accepts steering only on the first thread it creates.
    let continued = group
        .new_session(NewSessionRequest::new(dir.path()))
        .await
        .unwrap()
        .session_id;
    let cancelled = group
        .new_session(NewSessionRequest::new(dir.path()))
        .await
        .unwrap()
        .session_id;
    assert_ne!(continued, cancelled);
    let (mut ha, first) = group.start_turn(prompt(&cancelled, "hold")).unwrap();
    let (mut hb, second) = group.start_turn(prompt(&continued, "hold")).unwrap();
    let controls = async {
        tokio::join!(active(&mut ha), active(&mut hb));
        assert!(ha.cancel());
        while ha.snapshot().outcome == Outcome::Pending {
            ha.changed().await.unwrap();
        }
        assert_eq!(hb.snapshot().outcome, Outcome::Pending);
        assert_eq!(
            actions(&mut group, &continued).unwrap().state,
            SessionState::Busy
        );
        hb.steer("continue").await.unwrap();
    };
    let (left, right, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(first, second, controls)
    })
    .await
    .unwrap();
    assert_eq!(left.err(), Some(ClientError::Cancelled));
    assert_eq!(ha.snapshot().outcome, Outcome::Cancelled);
    assert_eq!(right.unwrap().execution.outcome, Outcome::Completed);
    assert!(!hb.cancel());
    group.disconnect().await.unwrap();
    let events = seen.lock().unwrap();
    let chunks = |id: &SessionId| {
        events
            .iter()
            .filter(|(s, _)| s == id)
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(chunks(&cancelled), ["ready"]);
    assert_eq!(chunks(&continued), ["ready", "continued"]);
}

#[tokio::test]
#[ignore = "requires runtime-test-agent"]
async fn probe_reuses_handshake_without_claiming_a_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = lookup("opencode").unwrap();
    let agent = Agent::builtin_acp(
        "a",
        recipe.id,
        peer("runtime-test-agent"),
        Default::default(),
    )
    .unwrap();
    let turnforge::native::Probe::Acp(response) = agent.probe(dir.path()).await.unwrap() else {
        panic!("expected ACP handshake")
    };
    let caps = recipe
        .negotiated_capabilities(&response.agent_capabilities)
        .unwrap();
    assert_eq!(caps.get(Feature::Load).declared, Support::Yes);
    assert_eq!(caps.get(Feature::Load).available, Support::Unknown);
    assert_eq!(caps.get(Feature::Image).available, Support::No);
    assert!(caps.model_choices.is_none() && caps.commands.is_none());
}
