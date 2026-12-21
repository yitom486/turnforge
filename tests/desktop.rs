#![cfg(feature = "native")]
#![cfg(feature = "sqlite")]
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use turnforge::{
    Channel, Harness, Key, State,
    native::{
        Agent, ClientError, Decision, Error, Interaction, Probe, Scope, Setting, Stop, Submission,
        ToolState, codex, stdio,
    },
};

fn peer() -> PathBuf {
    std::env::var_os("FORGEDESK_TEST_CODEX")
        .expect("set FORGEDESK_TEST_CODEX")
        .into()
}
fn key(dir: &Path) -> Key {
    Key::new(dir.to_str().unwrap(), "local", Channel::Topic, "topic")
}
fn acp(dir: &Path, mode: &str) -> Agent {
    Agent::acp(
        Scope::Account("owner/store"),
        "peer",
        peer().with_file_name(format!("acp-test-agent{}", std::env::consts::EXE_SUFFIX)),
        vec![dir.to_str().unwrap().into(), mode.into()],
        stdio::SessionOptions::default(),
    )
    .unwrap()
}
fn codex_agent() -> Agent {
    let mut config = codex::Config::default();
    config.program = peer();
    config.approval = codex::ApprovalPolicy::Never;
    Agent::codex(Scope::Account("owner/store"), config).unwrap()
}
fn start(
    dir: &Path,
    agent: Agent,
    id: &str,
    input: Submission,
) -> (turnforge::native::Job, mpsc::Receiver<String>) {
    let db = dir.join("db");
    let (tx, rx) = mpsc::channel();
    let job = agent
        .start(
            move || Harness::open(db),
            key(dir),
            id.into(),
            input,
            move |s| {
                let _ = tx.send(s.into());
            },
        )
        .unwrap();
    (job, rx)
}
fn text(s: &str) -> Submission {
    Submission::Text(s.into())
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn profiles_are_scoped_and_legacy_is_explicit() {
    let tmp = tempfile::tempdir().unwrap();
    let program = tmp.path().join("tool");
    let agent = |scope, args: Vec<String>| {
        Agent::acp(scope, "peer", program.clone(), args, Default::default()).unwrap()
    };
    let a = agent(Scope::Account("a"), vec!["a".into(), "bc".into()]);
    let b = agent(Scope::Account("b"), vec!["a".into(), "bc".into()]);
    let c = agent(Scope::Account("a"), vec!["ab".into(), "c".into()]);
    assert_ne!(a.profile(), b.profile());
    assert_ne!(a.profile(), c.profile());
    assert_ne!(
        a.profile(),
        agent(Scope::LegacyForgeDesk, vec!["a".into(), "bc".into()]).profile()
    );
    assert!(
        Agent::acp(
            Scope::Account(""),
            "peer",
            program,
            vec![],
            Default::default()
        )
        .is_err()
    );
    assert!(Agent::codex(Scope::LegacyForgeDesk, Default::default()).is_err());
}

#[test]
#[ignore = "requires local Codex test server"]
fn codex_replay_steer_restore_and_confirmed_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let run = |id, input| start(p, codex_agent(), id, text(input));
    let (job, rx) = run("1", "early");
    assert_eq!(job.wait().unwrap().output, "abc");
    assert_eq!(rx.iter().collect::<String>(), "abc");
    let (job, rx) = run("1", "early");
    assert_eq!(job.wait().unwrap().stop, Stop::Replay);
    assert!(rx.iter().next().is_none());
    let (job, rx) = run("2", "hold");
    assert_eq!(rx.recv_timeout(Duration::from_secs(6)).unwrap(), "ready");
    let steer = job.steering.clone().unwrap();
    let io = runtime();
    io.block_on(steer.steer("clarify")).unwrap();
    assert_eq!(io.block_on(job.finish()).unwrap().output, "readycontinued");
    let (job, rx) = run("3", "hold");
    assert_eq!(rx.recv_timeout(Duration::from_secs(6)).unwrap(), "ready");
    assert!(io.block_on(steer.steer("late")).is_err());
    job.cancel();
    assert!(matches!(
        job.wait(),
        Err(Error::Client(ClientError::Cancelled))
    ));
    let h = Harness::open(p.join("db")).unwrap();
    assert_eq!(h.status(&key(p), "3").unwrap(), Some(State::Cancelled));
    let log = fs::read_to_string(p.join("log")).unwrap();
    for (method, n) in [
        ("thread/start", 1),
        ("thread/resume", 2),
        ("turn/start", 3),
        ("turn/steer", 1),
        ("turn/interrupt", 1),
    ] {
        assert_eq!(log.matches(method).count(), n, "{method}");
    }
}

#[test]
#[ignore = "requires local ACP test agent"]
fn acp_confirmed_stops_queue_and_uncertain_disconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let run = |id, input| start(p, acp(p, "ok"), id, input).0.wait();
    assert_eq!(run("1", text("refuse")).unwrap().stop, Stop::Refusal);
    assert_eq!(run("1", text("refuse")).unwrap().stop, Stop::Replay);
    let mut h = Harness::open(p.join("db")).unwrap();
    h.enqueue(&key(p), acp(p, "ok").profile(), "2", "again")
        .unwrap();
    assert!(matches!(
        run("other", Submission::QueueHead),
        Err(Error::QueueChanged)
    ));
    assert_eq!(h.status(&key(p), "2").unwrap(), Some(State::Queued));
    assert_eq!(run("2", Submission::QueueHead).unwrap().output, "你好again");
    assert!(run("3", text("disconnect")).is_err());
    assert_eq!(h.status(&key(p), "3").unwrap(), Some(State::Sent));
    assert!(run("3", text("disconnect")).is_err());
    assert!(run("4", text("never send")).is_err());
    let log = fs::read_to_string(p.join("events")).unwrap();
    assert_eq!(log.matches("session/new").count(), 1);
    assert_eq!(log.matches("session/load").count(), 2);
    assert_eq!(log.matches("session/prompt").count(), 3);
}

#[test]
#[ignore = "requires local ACP test agent"]
fn acp_missing_history_and_empty_completion() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let run = |id| start(p, acp(p, "ok"), id, text("hello")).0.wait();
    assert_eq!(run("1").unwrap().stop, Stop::EndTurn);
    fs::remove_file(p.join("session")).unwrap();
    assert!(run("2").is_err());
    let log = fs::read_to_string(p.join("events")).unwrap();
    for method in ["session/new", "session/load", "session/prompt"] {
        assert_eq!(log.matches(method).count(), 1);
    }
    let dir = tempfile::tempdir().unwrap();
    let empty = || {
        start(dir.path(), acp(dir.path(), "legacy"), "a", text("empty"))
            .0
            .wait()
            .unwrap()
    };
    assert_eq!(empty().stop, Stop::NoText);
    assert_eq!(empty().stop, Stop::Replay);
}
#[test]
#[ignore = "requires local Codex test server"]
fn unconfirmed_cancel_keeps_the_receipt_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("mode"), "desk-ignore").unwrap();
    let (job, rx) = start(p, codex_agent(), "1", text("hold"));
    let cancel = job.cancellation();
    let result = job.finish();
    assert_eq!(rx.recv_timeout(Duration::from_secs(6)).unwrap(), "ready");
    cancel.cancel();
    assert!(matches!(
        runtime().block_on(result),
        Err(Error::Client(ClientError::CancelUnconfirmed))
    ));
    let h = Harness::open(p.join("db")).unwrap();
    assert_eq!(h.status(&key(p), "1").unwrap(), Some(State::Sent));
    assert!(
        start(p, codex_agent(), "2", text("again"))
            .0
            .wait()
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(p.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires local Codex test server"]
fn model_validation_precedes_dispatch_and_failed_readback_preserves_output() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let run = |id, level: &str| {
        let mut config = codex::Config::default();
        config.program = peer();
        config.approval = codex::ApprovalPolicy::Never;
        config.model = Some("big".into());
        config.effort = Some(level.into());
        let a = Agent::codex(Scope::Account("owner/store"), config).unwrap();
        start(p, a, id, text("inspect")).0.wait()
    };
    assert!(run("bad", "unsupported").is_err());
    assert!(
        !fs::read_to_string(p.join("log"))
            .unwrap()
            .contains("turn/start")
    );
    let first = run("1", "high").unwrap();
    let (scope, u) = first.usage.unwrap();
    assert_eq!(scope, turnforge::UsageScope::Turn);
    assert_eq!(
        (u.context_used, u.context_limit, u.total_tokens),
        (Some(25), Some(200), Some(500))
    );
    fs::write(p.join("wrong-selection"), "1").unwrap();
    let second = run("2", "high").unwrap();
    assert_eq!(u.cached_write_tokens, None);
    let (scope, resumed) = second.usage.unwrap();
    assert_eq!(scope, turnforge::UsageScope::Session);
    assert_eq!(resumed.total_tokens, Some(500));
    assert_eq!(resumed.context_used, Some(25));
    assert_eq!(resumed.cached_write_tokens, None);
    assert!(second.verification_failed);
    assert_eq!(second.output, "inspect");
    let replay = run("2", "high").unwrap();
    assert_eq!(replay.stop, Stop::Replay);
    assert!(replay.usage.is_none());
    assert_eq!(
        fs::read_to_string(p.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        2
    );
}

fn media(bytes: &[u8], audio: bool) -> Submission {
    use turnforge::Attachment;
    let attachment = if audio {
        Attachment::audio("audio/wav", bytes.to_vec())
    } else {
        Attachment::new("image/png", bytes.to_vec())
    }
    .unwrap();
    Submission::Media {
        text: "read".into(),
        attachment,
    }
}
const WAV: &[u8] = b"RIFF\x04\0\0\0WAVE";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

#[test]
#[ignore = "requires local ACP test agent"]
fn mixed_media_replay_is_order_sensitive_after_reopening_the_ledger() {
    use turnforge::Attachment;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let run = |reverse: bool| {
        let mut attachments = vec![
            Attachment::new("image/png", PNG.to_vec()).unwrap(),
            Attachment::audio("audio/wav", WAV.to_vec()).unwrap(),
        ];
        if reverse {
            attachments.reverse();
        }
        let (job, _) = start(
            p,
            acp(p, "media"),
            "ordered",
            Submission::Attachments {
                text: "read".into(),
                attachments,
            },
        );
        job.wait()
    };
    let reply = run(false).unwrap();
    let blocks: Value = serde_json::from_str(&reply.output).unwrap();
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[2]["type"], "audio");
    let history = Harness::open(p.join("db"))
        .unwrap()
        .history(&key(p))
        .unwrap();
    assert_eq!(history.len(), 1);
    assert!(!history[0].input.contains("UklGRg"));
    assert_eq!(run(false).unwrap().stop, Stop::Replay);
    assert!(matches!(
        run(true),
        Err(Error::Ledger(turnforge::Error::Conflict))
    ));
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires local ACP test agent"]
fn acp_media_order_legacy_receipt_and_changed_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let run = |data| start(p, acp(p, "media"), "one", media(data, true)).0;
    let job = run(WAV);
    assert!(job.steering.is_none());
    let reply = job.wait().unwrap();
    let blocks: serde_json::Value = serde_json::from_str(&reply.output).unwrap();
    assert_eq!(
        blocks,
        serde_json::json!([{"type":"text","text":"read"},{"type":"audio","mimeType":"audio/wav","data":"UklGRgQAAABXQVZF"}])
    );
    let h = Harness::open(p.join("db")).unwrap();
    let history = h.history(&key(p)).unwrap();
    assert_eq!(
        history[0].input,
        "read\n\n[附件 · audio/wav · 12 B · 1fe5a351bf0314c8a1840b023fd1e4cab3f0f123468940c241bd7bf20e989ab8]"
    );
    assert!(history[0].images.is_empty() && history[0].audio.is_empty());
    assert_eq!(run(WAV).wait().unwrap().stop, Stop::Replay);
    assert!(matches!(
        run(&[WAV, b"more"].concat()).wait(),
        Err(Error::Ledger(turnforge::Error::Conflict))
    ));
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires local Codex test server"]
fn codex_image_is_sent_once_in_native_order() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("mode"), "media").unwrap();
    let mut c = codex::Config::default();
    c.program = peer();
    let (job, _) = start(
        p,
        Agent::codex(Scope::Account("local"), c).unwrap(),
        "one",
        media(PNG, false),
    );
    assert!(job.steering.is_none());
    let reply = job.wait().unwrap();
    let blocks: serde_json::Value = serde_json::from_str(&reply.output).unwrap();
    assert_eq!(
        blocks,
        serde_json::json!([{"type":"text","text":"read"},{"type":"image","url":"data:image/png;base64,iVBORw0KGgo="}])
    );
    assert_eq!(
        fs::read_to_string(p.join("log"))
            .unwrap()
            .matches("turn/start")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires both local test peers"]
fn missing_media_support_stops_before_binding_or_sending() {
    for mode in ["links", "desk-read", "vision"] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        fs::write(p.join("mode"), mode).unwrap();
        let (agent, log, method) = match mode {
            "links" => (acp(p, mode), "events", "session/prompt"),
            "vision" => {
                let mut c = codex::Config::default();
                c.program = peer();
                (
                    Agent::codex(Scope::Account("local"), c).unwrap(),
                    "log",
                    "turn/start",
                )
            }
            _ => (codex_agent(), "log", "turn/start"),
        };
        let result = start(p, agent, "unsupported", media(WAV, true)).0.wait();
        assert!(
            matches!(
                result,
                Err(Error::Client(
                    ClientError::UnsupportedBlock("audio") | ClientError::UnconfirmedBlock("audio")
                ))
            ),
            "{mode} {result:?}"
        );
        assert!(!fs::read_to_string(p.join(log)).unwrap().contains(method));
        let h = Harness::open(p.join("db")).unwrap();
        assert_eq!(h.status(&key(p), "unsupported").unwrap(), None);
    }
}

#[test]
#[ignore = "requires both local test peers"]
fn discovery_does_not_create_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let io = runtime();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let Probe::Codex(models) = io.block_on(codex_agent().probe(p)).unwrap() else {
        panic!()
    };
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "big");
    assert!(
        !fs::read_to_string(p.join("log"))
            .unwrap()
            .contains("thread/")
    );
    let Probe::Acp(info) = io.block_on(acp(p, "media").probe(p)).unwrap() else {
        panic!()
    };
    assert!(info.agent_capabilities.prompt_capabilities.audio);
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["initialize", "eof"]
    );
}

#[test]
#[ignore = "requires local ACP test agent"]
fn acp_controls_snapshot_and_tool_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let (tx, rx) = mpsc::channel();
    let a = acp(p, "controls")
        .with_acp_settings(vec![
            Setting::Select("llm".into(), "big".into()),
            Setting::Select("depth".into(), "high".into()),
        ])
        .unwrap()
        .with_tool_events(move |e| tx.send(e).unwrap());
    let (context, updates) = mpsc::channel();
    let a = a.with_context(move |used, cap| context.send((used, cap)).unwrap());
    let job = start(p, a, "1", text("test")).0;
    #[cfg(feature = "chord")]
    let metrics = job.metrics();
    let reply = job.wait().unwrap();
    #[cfg(feature = "chord")]
    {
        let snapshot = metrics.snapshot();
        assert_eq!(
            (
                snapshot.tools.observed,
                snapshot.tools.completed,
                snapshot.tools.timed
            ),
            (1, 1, 1)
        );
        assert!(!snapshot.tools.partial);
        assert!(snapshot.elapsed_ms.is_some());
        assert_eq!(
            (snapshot.context_used, snapshot.context_limit),
            (Some(20), Some(128))
        );
        assert_eq!(snapshot.usage, vec![reply.usage.unwrap()]);
        assert!(metrics.subscribe().is_err());
    }
    assert_eq!(updates.iter().collect::<Vec<_>>(), [(20, 128)]);
    assert_eq!(reply.stop, Stop::NoText);
    let snapshot = reply.controls.unwrap();
    assert_eq!(snapshot.options[0].name, "Model");
    assert!(snapshot.commands.is_none());
    let events: Vec<_> = rx.iter().collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, events[1].id);
    assert_eq!(events[0].state, Some(ToolState::Running));
    assert_eq!(events[1].state, Some(ToolState::Completed));
    assert!(!format!("{events:?}").contains("private"));
    let (scope, usage) = reply.usage.unwrap();
    assert_eq!(scope, turnforge::UsageScope::Snapshot);
    assert_eq!(
        (usage.total_tokens, usage.context_limit),
        (Some(25), Some(128))
    );
    let bad = acp(p, "controls")
        .with_acp_settings(vec![Setting::Select("llm".into(), "big".into())])
        .unwrap();
    assert!(start(p, bad, "2", text("bad")).0.wait().is_err());
    assert_eq!(
        Harness::open(p.join("db"))
            .unwrap()
            .status(&key(p), "2")
            .unwrap(),
        None
    );
    assert_eq!(
        fs::read_to_string(p.join("events"))
            .unwrap()
            .matches("session/prompt")
            .count(),
        1
    );
}

#[test]
#[ignore = "requires local ACP test agent"]
fn modes_and_command_snapshots() {
    for (mode, method) in [
        ("dual", "session/set_config_option"),
        ("legacy", "session/set_mode"),
        ("catalog", "session/prompt"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let mut a = acp(p, mode);
        if mode != "catalog" {
            a = a
                .with_acp_settings(vec![Setting::Mode("plan".into())])
                .unwrap();
        }
        let controls = start(p, a, "1", text("controls"))
            .0
            .wait()
            .unwrap()
            .controls
            .unwrap();
        match mode {
            "legacy" => assert_eq!(controls.modes.unwrap().current_mode_id.to_string(), "read"),
            "catalog" => assert!(controls.commands.unwrap().is_empty()),
            _ => assert!(!controls.options.is_empty()),
        }
        assert_eq!(
            fs::read_to_string(p.join("events"))
                .unwrap()
                .matches(method)
                .count(),
            1
        );
    }
}

#[test]
#[ignore = "requires local Codex test server"]
fn codex_tool_state_and_patch_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let (tx, rx) = mpsc::channel();
    let mut c = codex::Config::default();
    c.program = peer();
    c.approval = codex::ApprovalPolicy::Never;
    c.model = Some("big".into());
    c.effort = Some("high".into());
    let a = Agent::codex(Scope::Account("owner/store"), c)
        .unwrap()
        .with_tool_events(move |e| tx.send(e).unwrap());
    let (context, updates) = mpsc::channel();
    let a = a.with_context(move |used, cap| context.send((used, cap)).unwrap());
    let reply = start(p, a, "1", text("inspect")).0.wait().unwrap();
    assert_eq!(updates.iter().collect::<Vec<_>>(), [(25, 200)]);
    assert_eq!(reply.model.as_deref(), Some("big"));
    let events: Vec<_> = rx.iter().collect();
    assert_eq!(events.len(), 5);
    assert!(events.iter().all(|e| e.turn_id.is_some()));
    assert!(
        events
            .iter()
            .any(|e| e.id == "cmd" && e.state == Some(ToolState::Failed))
    );
    assert!(events.iter().any(|e| e.id == "file" && e.files == Some(2)));
    assert!(
        events
            .iter()
            .any(|e| e.id == "file" && e.state == Some(ToolState::Completed))
    );
}

fn review_input(extra: usize) -> String {
    json!({"toolCall":{"toolCallId":"test","title":"run","name":"run","rawInput":{"data":"v".repeat(extra)}},
           "options":[{"name":"Always","optionId":"always","kind":"allow_always"},{"name":"Once","optionId":"yes","kind":"allow_once"},{"name":"No","optionId":"no","kind":"reject_once"}]}).to_string()
}

#[test]
#[ignore = "requires local ACP test agent"]
fn approval_only_selects_complete_unambiguous_single_use_options() {
    for (bytes, decision, expected) in [
        (0, Decision::AllowOnce, "yes"),
        (0, Decision::RejectOnce, "no"),
        (16384, Decision::AllowOnce, "cancelled"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let a = acp(p, "policy").with_interactions(move |i| {
            let Interaction::Approval {
                can_allow,
                can_reject,
                details,
                reply,
                ..
            } = i
            else {
                panic!()
            };
            assert_eq!(can_allow, bytes == 0);
            assert_eq!(details.is_some(), can_allow);
            assert!(can_reject);
            assert!(reply.send(decision).is_ok());
        });
        assert_eq!(
            start(p, a, "1", text(&review_input(bytes)))
                .0
                .wait()
                .unwrap()
                .output,
            expected
        );
    }
}
#[test]
#[ignore = "requires local ACP test agent"]
fn live_approval_cancellation_is_isolated_from_form_with_same_native_id() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let review = acp(a.path(), "review-cancel").with_interactions(move |card| {
        let _ = tx.send(card);
    });
    let job = start(a.path(), review, "same", text(&review_input(0))).0;
    let Interaction::Approval { mut reply, .. } = rx.recv_timeout(Duration::from_secs(6)).unwrap()
    else {
        panic!()
    };
    let (tx, rx) = mpsc::channel();
    let opts = stdio::SessionOptions {
        permissions: stdio::Permissions::new(stdio::PermissionMode::Auto),
        ..Default::default()
    };
    let agent = Agent::acp(
        Scope::Account("second/store"),
        "peer",
        peer().with_file_name(format!("acp-test-agent{}", std::env::consts::EXE_SUFFIX)),
        vec![b.path().to_str().unwrap().into(), "forms".into()],
        opts,
    )
    .unwrap()
    .with_interactions(move |form| {
        let _ = tx.send(form);
    });
    let form_job = start(b.path(), agent, "same", text("language")).0;
    #[cfg(feature = "chord")]
    let form_status = form_job.observer();
    let Interaction::AcpForm(form, answer) = rx.recv_timeout(Duration::from_secs(6)).unwrap()
    else {
        panic!()
    };
    assert!(matches!(
        form.mode,
        turnforge::native::ElicitationMode::Form(_)
    ));
    job.cancel();
    runtime().block_on(async {
        tokio::time::timeout(Duration::from_secs(6), reply.closed())
            .await
            .unwrap()
    });
    assert!(reply.send(Decision::AllowOnce).is_err());
    #[cfg(feature = "chord")]
    assert_eq!(
        form_status.snapshot(),
        turnforge::native::Phase::WaitingForInput
    );
    assert!(matches!(
        job.wait(),
        Err(Error::Client(ClientError::Cancelled))
    ));
    assert!(
        answer
            .send(stdio::FormAnswer::Submit(
                [("language".into(), stdio::Field::String("ja".into()))].into()
            ))
            .is_ok()
    );
    assert_eq!(form_job.wait().unwrap().output, "accept");
    #[cfg(feature = "chord")]
    assert_eq!(form_status.snapshot(), turnforge::native::Phase::Completed);
}

#[test]
#[ignore = "requires local Codex test server"]
fn native_questions_and_two_form_protocols_stay_separate() {
    for prompt in ["valid", "form", "extended"] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        fs::write(p.join("mode"), "plan").unwrap();
        let mut c = codex::Config::default();
        c.program = peer();
        c.effort = Some("high".into());
        c.collaboration_mode = Some(codex::CollaborationMode::Plan);
        if prompt == "extended" {
            use turnforge::native::mcp::{McpServer, McpServerStdio};
            c.mcp_servers
                .push(McpServer::Stdio(McpServerStdio::new("math", "fake")));
        }
        let a = Agent::codex(Scope::Account("local"), c)
            .unwrap()
            .with_interactions(move |request| match request {
                Interaction::Questions(q, tx) => {
                    assert_eq!(prompt, "valid");
                    assert!(q.questions[1].is_secret);
                    assert!(
                        tx.send([("lang".into(), vec!["Japanese".into()])].into())
                            .is_ok()
                    );
                }
                Interaction::McpForm(f, tx) => {
                    assert_eq!(prompt, "form");
                    assert_eq!(f.server_name, "math");
                    assert!(
                        tx.send(codex::FormAnswer::Submit(
                            [("n".into(), codex::Field::Integer(17))].into()
                        ))
                        .is_ok()
                    );
                }
                Interaction::OpenAiForm(_, tx) => {
                    assert_eq!(prompt, "extended");
                    assert!(tx.send(codex::FormAnswer::Decline).is_ok());
                }
                _ => panic!("unexpected protocol"),
            });
        let reply = start(p, a, "1", text(prompt)).0.wait().unwrap();
        let output: Value = serde_json::from_str(&reply.output).unwrap();
        match prompt {
            "valid" => assert_eq!(output["answers"]["lang"]["answers"][0], "Japanese"),
            "form" => assert_eq!(output, json!({"action":"accept","content":{"n":17}})),
            _ => assert_eq!(output, json!({"action":"decline"})),
        }
    }
}

#[test]
#[ignore = "requires local ACP test agent"]
fn queue_preview_only_receives_the_requested_head() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let mut h = Harness::open(p.join("db")).unwrap();
    h.enqueue(&key(p), acp(p, "ok").profile(), "q1", "original")
        .unwrap();
    let (tx, rx) = mpsc::channel();
    for id in ["stale", "q1"] {
        let sink = tx.clone();
        let agent =
            acp(p, "ok").with_queue_claim(move |value| sink.send(value.to_owned()).unwrap());
        let result = start(p, agent, id, Submission::QueueHead).0.wait();
        if id == "stale" {
            assert!(matches!(result, Err(Error::QueueChanged)));
            assert!(!p.join("events").exists());
            assert!(rx.try_recv().is_err());
        } else {
            assert_eq!(result.unwrap().output, "你好original");
            assert_eq!(rx.recv().unwrap(), "original");
        }
    }
}

#[test]
fn unrepresentable_input_is_rejected_before_process_start() {
    use turnforge::Attachment;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let build = || {
        Agent::acp(
            Scope::Account("a"),
            "peer",
            p.join("never-run"),
            vec![],
            Default::default(),
        )
        .unwrap()
    };
    let mut too_large = WAV.to_vec();
    too_large.resize(4 * 1024 * 1024 + 1, 0);
    let gif = Attachment::new("image/gif", b"GIF89a".to_vec()).unwrap();
    for submit in [
        media(&too_large, true),
        Submission::Media {
            text: "test".into(),
            attachment: gif,
        },
        text(&format!("x{}", "\0".repeat(1500000))),
    ] {
        let result = start(p, build(), "invalid", submit).0.wait();
        assert!(matches!(
            result,
            Err(Error::Client(
                ClientError::InputLimit | ClientError::InvalidBlock
            ))
        ));
        assert_eq!(
            Harness::open(p.join("db"))
                .unwrap()
                .status(&key(p), "invalid")
                .unwrap(),
            None
        );
    }
}

#[cfg(feature = "chord")]
#[test]
#[ignore = "requires local ACP test agent"]
fn read_only_windows_follow_approval_and_stop_even_with_retained_controls() {
    use turnforge::{chord::Error as ChordError, native::Phase};
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let agent = acp(dir.path(), "review-cancel").with_interactions(move |card| {
        tx.send(card).unwrap();
    });
    let job = start(dir.path(), agent, "secret-id", text(&review_input(0))).0;
    let mut first = job.observer();
    let mut second = first.clone();
    let control = job.cancellation();
    let Interaction::Approval { reply, .. } = rx.recv_timeout(Duration::from_secs(6)).unwrap()
    else {
        panic!()
    };
    assert_eq!(first.snapshot(), Phase::WaitingForApproval);
    assert_eq!(job.observer().snapshot(), Phase::WaitingForApproval);
    let mut events = first.subscribe().unwrap();
    drop(job.observer());
    assert!(!reply.is_closed());
    control.cancel();
    assert!(matches!(
        job.wait(),
        Err(Error::Client(ClientError::Cancelled))
    ));
    assert!(reply.send(Decision::AllowOnce).is_err());
    control.cancel();
    runtime().block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            assert_eq!(events.recv().await.unwrap(), Phase::Stopping);
            assert_eq!(events.recv().await.unwrap(), Phase::Cancelled);
            assert_eq!(first.changed().await, Ok(Phase::Cancelled));
            assert_eq!(second.changed().await, Ok(Phase::Cancelled));
            assert_eq!(first.changed().await, Err(ChordError::Closed));
            assert_eq!(second.snapshot(), Phase::Cancelled);
        })
        .await
        .unwrap();
    });
}

#[cfg(feature = "chord")]
#[test]
#[ignore = "requires local Codex test server"]
fn observers_retain_silent_replay_and_startup_error_after_completion() {
    use turnforge::native::Phase;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    fs::write(p.join("mode"), "desk-read").unwrap();
    for phase in [Phase::Completed, Phase::Replayed] {
        let (job, rx) = start(p, codex_agent(), "id", text("early"));
        let observer = job.observer();
        assert_eq!(job.wait().unwrap().output, "abc");
        assert_eq!(observer.snapshot(), phase);
        if phase == Phase::Replayed {
            assert_eq!(rx.iter().count(), 0);
        }
    }
    let (job, _) = start(p, codex_agent(), "id", text("conflicting"));
    let observer = job.observer();
    assert!(matches!(
        job.wait(),
        Err(Error::Ledger(turnforge::Error::Conflict))
    ));
    assert_eq!(observer.snapshot(), Phase::CheckReceipt);
}

fn start_pooled(
    dir: &Path,
    pool: &turnforge::native::SessionPool,
    agent: Agent,
    id: &str,
    input: Submission,
) -> (turnforge::native::Job, mpsc::Receiver<String>) {
    let db = dir.join("db");
    let (tx, rx) = mpsc::channel();
    let job = agent
        .start_pooled(
            pool,
            move || Harness::open(db),
            key(dir),
            id.into(),
            input,
            move |s| {
                let _ = tx.send(s.into());
            },
        )
        .unwrap();
    (job, rx)
}

#[test]
#[ignore = "requires local Codex test server"]
fn pooled_codex_reuses_warm_connection_across_turns_steer_cancel_and_config_changes() {
    use turnforge::native::SessionPool;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let pool = SessionPool::new();
    let run = |id, input| start_pooled(p, &pool, codex_agent(), id, text(input));

    let (job, rx) = run("1", "early");
    assert_eq!(job.wait().unwrap().output, "abc");
    assert_eq!(rx.iter().collect::<String>(), "abc");
    assert!(pool.has_warm(&key(p)));
    assert_eq!((pool.stats().hits, pool.stats().misses), (0, 1));

    // Silent replay must neither send RPCs nor disturb the warm connection.
    let (job, rx) = run("1", "early");
    assert_eq!(job.wait().unwrap().stop, Stop::Replay);
    assert!(rx.iter().next().is_none());
    assert!(pool.has_warm(&key(p)));

    // Turn 2: pool hit + steering.
    let (job, rx) = run("2", "hold");
    assert_eq!(rx.recv_timeout(Duration::from_secs(6)).unwrap(), "ready");
    let steer = job.steering.clone().unwrap();
    let io = runtime();
    io.block_on(steer.steer("clarify")).unwrap();
    assert_eq!(io.block_on(job.finish()).unwrap().output, "readycontinued");
    assert_eq!((pool.stats().hits, pool.stats().misses), (1, 1));

    // Turn 3: pool hit + confirmed cancellation keeps the warm connection reusable.
    let (job, rx) = run("3", "hold");
    assert_eq!(rx.recv_timeout(Duration::from_secs(6)).unwrap(), "ready");
    job.cancel();
    assert!(matches!(
        job.wait(),
        Err(Error::Client(ClientError::Cancelled))
    ));
    assert_eq!(
        Harness::open(p.join("db"))
            .unwrap()
            .status(&key(p), "3")
            .unwrap(),
        Some(State::Cancelled)
    );
    assert!(pool.has_warm(&key(p)));

    // Turn 4: still hits the same warm connection with zero thread/resume.
    let (job, _) = run("4", "again");
    assert_eq!(job.wait().unwrap().output, "again");
    assert_eq!((pool.stats().hits, pool.stats().misses), (3, 1));
    let log = fs::read_to_string(p.join("log")).unwrap();
    assert_eq!(log.matches("initialize\n").count(), 1);
    assert_eq!(log.matches("thread/start").count(), 1);
    assert_eq!(log.matches("thread/resume").count(), 0);
    assert_eq!(log.matches("turn/start").count(), 4);

    // Turn 5: changing sandbox disconnects the warm process cleanly before reopening.
    fs::write(p.join("mode"), "desk-write").unwrap();
    let mut write_cfg = codex::Config::default();
    write_cfg.program = peer();
    write_cfg.approval = codex::ApprovalPolicy::Never;
    write_cfg.sandbox = codex::Sandbox::WorkspaceWrite;
    let write_agent = Agent::codex(Scope::Account("owner/store"), write_cfg).unwrap();
    let (job, _) = start_pooled(p, &pool, write_agent, "5", text("writable"));
    assert_eq!(job.wait().unwrap().output, "writable");
    assert_eq!((pool.stats().hits, pool.stats().misses), (3, 2));
    let log = fs::read_to_string(p.join("log")).unwrap();
    assert_eq!(log.matches("initialize\n").count(), 2);
    assert_eq!(log.matches("thread/resume").count(), 1);
    assert_eq!(log.matches("turn/start").count(), 5);

    // Turn 6: mid-turn crash evicts the dead connection and leaves receipt pending.
    let mut crash_cfg = codex::Config::default();
    crash_cfg.program = peer();
    crash_cfg.approval = codex::ApprovalPolicy::Never;
    crash_cfg.sandbox = codex::Sandbox::WorkspaceWrite;
    let crash_agent = Agent::codex(Scope::Account("owner/store"), crash_cfg).unwrap();
    let (job, _) = start_pooled(p, &pool, crash_agent, "6", text("crash"));
    assert!(job.wait().is_err());
    assert!(!pool.has_warm(&key(p)));
    assert_eq!(
        Harness::open(p.join("db"))
            .unwrap()
            .status(&key(p), "6")
            .unwrap(),
        Some(State::Sent)
    );
    assert!(run("7", "never-retry").0.wait().is_err());
    pool.shutdown_and_wait(Duration::from_secs(2));
}

#[test]
#[ignore = "requires local ACP test agent"]
fn pooled_acp_reuses_warm_connection_rebinds_interactions_and_reclaims_idle() {
    use std::sync::{Arc, Mutex};
    use turnforge::native::{PoolConfig, SessionPool};

    // Part 1: multi-turn reuse, queue-claim delivery, confirmed cancel, and idle TTL expiry.
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let pool = SessionPool::with_config(PoolConfig {
        idle_timeout: Duration::from_millis(200),
        max_idle: 4,
    });
    assert_eq!(
        start_pooled(p, &pool, acp(p, "ok"), "1", text("first"))
            .0
            .wait()
            .unwrap()
            .output,
        "你好first"
    );
    let mut h = Harness::open(p.join("db")).unwrap();
    h.enqueue(&key(p), acp(p, "ok").profile(), "2", "queued")
        .unwrap();
    let claimed = Arc::new(Mutex::new(None));
    let capture = claimed.clone();
    let queued_agent = acp(p, "ok").with_queue_claim(move |s| {
        *capture.lock().unwrap() = Some(s.to_owned());
    });
    assert_eq!(
        start_pooled(p, &pool, queued_agent, "2", Submission::QueueHead)
            .0
            .wait()
            .unwrap()
            .output,
        "你好queued"
    );
    assert_eq!(claimed.lock().unwrap().as_deref(), Some("queued"));
    let (job, rx) = start_pooled(p, &pool, acp(p, "ok"), "3", text("hold"));
    assert_eq!(rx.recv_timeout(Duration::from_secs(6)).unwrap(), "ready");
    job.cancel();
    assert!(matches!(
        job.wait(),
        Err(Error::Client(ClientError::Cancelled))
    ));
    let log = fs::read_to_string(p.join("events")).unwrap();
    assert_eq!(log.matches("initialize").count(), 1);
    assert_eq!(log.matches("session/new").count(), 1);
    assert_eq!(log.matches("session/load").count(), 0);
    assert_eq!(log.matches("session/prompt").count(), 3);
    assert_eq!((pool.stats().hits, pool.stats().misses), (2, 1));

    // Wait for idle timeout reclamation.
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while pool.stats().idle > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "idle slot did not expire"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(pool.stats().evictions >= 1);
    assert_eq!(
        start_pooled(p, &pool, acp(p, "ok"), "4", text("restored"))
            .0
            .wait()
            .unwrap()
            .output,
        "你好restored"
    );
    let log = fs::read_to_string(p.join("events")).unwrap();
    assert_eq!(log.matches("session/load").count(), 1);
    pool.shutdown_and_wait(Duration::from_secs(2));

    // Part 2: per-turn interaction sinks rebind cleanly on a warm connection.
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path();
    let form_pool = SessionPool::new();
    for (turn_id, answer, expected) in [
        (
            "f1",
            stdio::FormAnswer::Submit(
                [("language".to_owned(), stdio::Field::String("ja".to_owned()))]
                    .into_iter()
                    .collect(),
            ),
            "accept",
        ),
        ("f2", stdio::FormAnswer::Decline, "decline"),
    ] {
        let (tx, rx) = mpsc::channel();
        let agent = acp(f, "forms").with_interactions(move |card| {
            tx.send(card).unwrap();
        });
        let (job, _) = start_pooled(f, &form_pool, agent, turn_id, text("language?"));
        let Interaction::AcpForm(_, reply) = rx.recv_timeout(Duration::from_secs(6)).unwrap()
        else {
            panic!("expected form interaction");
        };
        assert!(reply.send(answer).is_ok());
        assert_eq!(job.wait().unwrap().output, expected);
    }
    let form_log = fs::read_to_string(f.join("events")).unwrap();
    assert_eq!(form_log.matches("initialize").count(), 1);
    assert_eq!(form_log.matches("session/new").count(), 1);
    assert_eq!(form_log.matches("session/load").count(), 0);
    assert_eq!(form_log.matches("session/prompt").count(), 2);
    assert_eq!(form_pool.stats().hits, 1);
    form_pool.shutdown_and_wait(Duration::from_secs(2));
}

#[test]
#[ignore = "requires local ACP test agent"]
fn pooled_lru_evicts_oldest_idle_connection_when_capacity_exceeded() {
    use turnforge::native::{PoolConfig, SessionPool};
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let pool = SessionPool::with_config(PoolConfig {
        idle_timeout: Duration::from_secs(60),
        max_idle: 1,
    });
    assert_eq!(
        start_pooled(a.path(), &pool, acp(a.path(), "ok"), "1", text("a"))
            .0
            .wait()
            .unwrap()
            .output,
        "你好a"
    );
    assert!(pool.has_warm(&key(a.path())));
    assert_eq!(
        start_pooled(b.path(), &pool, acp(b.path(), "ok"), "1", text("b"))
            .0
            .wait()
            .unwrap()
            .output,
        "你好b"
    );
    assert!(!pool.has_warm(&key(a.path())));
    assert!(pool.has_warm(&key(b.path())));
    assert_eq!(pool.stats().idle, 1);
    assert_eq!(pool.stats().evictions, 1);
    pool.shutdown_and_wait(Duration::from_secs(2));
    assert_eq!(pool.stats().idle, 0);
}

#[test]
#[ignore = "requires local test peers"]
fn history_parts_are_scoped_to_completed_jobs_and_survive_reopen() {
    use turnforge::{ChangeKind, ToolOutcome, TurnPart};
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    fs::write(p.join("mode"), "desk-read").unwrap();
    let pool = turnforge::native::SessionPool::new();
    let (tx, rx) = mpsc::channel();
    let (job, _) = start_pooled(
        p,
        &pool,
        codex_agent().with_summary(move |delta| tx.send(delta.to_owned()).unwrap()),
        "first",
        text("details"),
    );
    job.wait().unwrap();
    assert_eq!(rx.try_iter().collect::<String>(), "summary");
    let (job, _) = start_pooled(
        p,
        &pool,
        codex_agent().with_history_parts(),
        "next",
        text("early"),
    );
    job.wait().unwrap();
    assert_eq!(pool.stats().hits, 1);
    let h = Harness::open(p.join("db")).unwrap();
    let results = h.turn_parts(&key(p), &["first", "next"]).unwrap();
    let parts = &results["first"];
    assert!(
        parts
            .items
            .iter()
            .any(|item| matches!(item,TurnPart::Summary{text} if text=="summary"))
    );
    assert!(parts.items.iter().any(
        |item| matches!(item,TurnPart::Tool{outcome:ToolOutcome::Completed,changes,..}
        if changes.len()==1 && changes[0].path=="d" && changes[0].change==ChangeKind::Add)
    ));
    assert!(!serde_json::to_string(parts).unwrap().contains("private"));
    assert!(!results.contains_key("next"));
    let other = Key::new(p.to_str().unwrap(), "someone", Channel::Topic, "topic");
    assert!(h.turn_parts(&other, &["first"]).unwrap().is_empty());
    pool.shutdown_and_wait(Duration::from_secs(2));

    let acp_dir = tempfile::tempdir().unwrap();
    let p = acp_dir.path();
    let (job, _) = start(
        p,
        acp(p, "controls").with_history_parts(),
        "one",
        text("timeline"),
    );
    assert_eq!(job.wait().unwrap().output, "public reply");
    let h = Harness::open(p.join("db")).unwrap();
    let results = h.turn_parts(&key(p), &["one"]).unwrap();
    let parts = &results["one"];
    assert!(
        parts
            .items
            .iter()
            .any(|item| matches!(item,TurnPart::Summary{text} if text=="公开摘要"))
    );
    assert!(parts.items.iter().any(
        |item| matches!(item,TurnPart::Tool{outcome:ToolOutcome::Completed,changes,..}
        if changes.len()==1 && changes[0].path=="src/demo.rs")
    ));
    let json = serde_json::to_string(parts).unwrap();
    for private in ["secret", "hidden title", "private"] {
        assert!(!json.contains(private));
    }
}
