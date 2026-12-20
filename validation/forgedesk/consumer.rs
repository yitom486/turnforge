//! A standalone desktop consumer with only turnforge with native and chord.
use std::{fs, path::PathBuf};
use turnforge::{
    Channel, Harness, Key,
    native::{Agent, Phase, Scope, Stop, Submission, codex},
};

fn main() {
    let root = PathBuf::from(std::env::var_os("FORGEDESK_MIGRATION_DIR").unwrap());
    let server = PathBuf::from(std::env::var_os("FORGEDESK_TEST_CODEX").unwrap());
    let topic = "00000001760000000000-00000000-0000-4000-8000-000000000001";
    let run = |name: &str, id: &str, input: &str| {
        let dir = root.join(name).canonicalize().unwrap();
        let workspace = dir.to_str().unwrap();
        let (agent, topic) = if name == "codex" {
            let mut config = codex::Config::default();
            config.program = server.clone();
            config.approval = codex::ApprovalPolicy::Never;
            (
                Agent::codex(Scope::LegacyForgeDesk, config).unwrap(),
                topic.to_owned(),
            )
        } else {
            let program =
                server.with_file_name(format!("acp-test-agent{}", std::env::consts::EXE_SUFFIX));
            let args = vec![
                workspace.into(),
                if name == "empty" { "legacy" } else { "ok" }.into(),
            ];
            (
                Agent::acp(
                    Scope::LegacyForgeDesk,
                    "peer",
                    program,
                    args,
                    Default::default(),
                )
                .unwrap(),
                format!("{topic}~peer"),
            )
        };
        let key = Key::new(workspace, "local", Channel::Topic, &topic);
        let db = root.join("sessions.sqlite");
        let job = agent
            .start(
                move || Harness::open(db),
                key,
                id.into(),
                Submission::Text(input.into()),
                |_| {},
            )
            .unwrap();
        // Both views can outlive the worker. Neither receives the original reply.
        let first = job.observer();
        let second = first.clone();
        let metrics = job.metrics();
        let result = job.wait();
        let phase = match &result {
            Ok(r) if r.stop == Stop::Replay => Phase::Replayed,
            Ok(_) => Phase::Completed,
            Err(_) => Phase::CheckReceipt,
        };
        assert_eq!(first.snapshot(), phase);
        assert_eq!(second.snapshot(), phase);
        assert!(metrics.subscribe().is_err());
        match phase {
            Phase::Replayed => assert_eq!(metrics.snapshot(), Default::default()),
            Phase::Completed => assert!(metrics.snapshot().elapsed_ms.is_some()),
            _ => {}
        }
        result
    };
    for (name, log, id, input) in [
        ("codex", "log", "one", "early"),
        ("acp", "events", "a", "refuse"),
        ("empty", "events", "zero", "no message"),
    ] {
        let path = root.join(name).join(log);
        let before = fs::read(&path).unwrap();
        assert_eq!(run(name, id, input).unwrap().stop, Stop::Replay);
        assert_eq!(fs::read(path).unwrap(), before);
    }
    let before = fs::read(root.join("ambiguous/events")).unwrap();
    assert!(run("ambiguous", "lost", "disconnect").is_err());
    assert_eq!(fs::read(root.join("ambiguous/events")).unwrap(), before);
    assert!(run("missing", "after", "never send").is_err());
    assert_eq!(run("codex", "native", "second").unwrap().output, "second");
    assert_eq!(run("acp", "native", "again").unwrap().output, "你好again");
    let log = fs::read_to_string(root.join("codex/log")).unwrap();
    assert_eq!(log.matches("thread/start").count(), 1);
    assert_eq!(log.matches("thread/resume").count(), 2);
    assert_eq!(log.matches("turn/start").count(), 3);
    for (name, loads, prompts) in [("acp", 3, 4), ("missing", 2, 1)] {
        let log = fs::read_to_string(root.join(name).join("events")).unwrap();
        assert_eq!(log.matches("session/new").count(), 1);
        assert_eq!(log.matches("session/load").count(), loads);
        assert_eq!(log.matches("session/prompt").count(), prompts);
    }
    desktop_inputs(&root, &server, topic);
    println!(
        "Single-dependency native consumer verified read-only observers, tool metrics, legacy Codex and ACP receipts, media, controls, approvals and forms."
    );
}

// New calls use account-scoped profiles. Only the known legacy fixture uses LegacyForgeDesk.
fn desktop_inputs(root: &std::path::Path, server: &std::path::Path, topic: &str) {
    use turnforge::{
        Attachment,
        native::{Decision, Interaction, Setting, ToolState, stdio},
    };
    let db = root.join("sessions.sqlite");
    let program = server.with_file_name(format!("acp-test-agent{}", std::env::consts::EXE_SUFFIX));
    for mode in ["media", "controls", "policy", "forms"] {
        let replay = mode == "media";
        let dir = root.join(mode);
        if !replay {
            fs::create_dir(&dir).unwrap();
        }
        let directory = dir.canonicalize().unwrap();
        let workspace = directory.to_str().unwrap();
        let scope = if replay {
            Scope::LegacyForgeDesk
        } else {
            Scope::Account("test-owner/store")
        };
        let key = Key::new(workspace, "local", Channel::Topic, &format!("{topic}~peer"));
        let mut agent = Agent::acp(
            scope,
            "peer",
            program.clone(),
            vec![workspace.into(), mode.into()],
            Default::default(),
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        agent = agent.with_tool_events(move |tool| {
            let _ = tx.send(tool);
        });
        let submission=match mode {
            "media"=>Submission::Media{text:"listen".into(),attachment:Attachment::audio("audio/wav",b"RIFF\x04\0\0\0WAVE".to_vec()).unwrap()},
            "controls"=>{
                agent=agent.with_acp_settings(vec![Setting::Select("llm".into(),"big".into()),Setting::Select("depth".into(),"high".into())]).unwrap();
                Submission::Text("inspect".into())
            }
            "policy"=>Submission::Text(r#"{"toolCall":{"toolCallId":"demo","title":"demo"},"options":[{"name":"No","optionId":"no","kind":"reject_once"}]}"#.into()),
            _=>Submission::Text("language?".into())
        };
        // Fixture decisions only. A real app moves the one-shot sender to the intended window.
        agent = agent.with_interactions(|request| match request {
            Interaction::Approval {
                can_reject: true,
                reply,
                ..
            } => {
                assert!(reply.send(Decision::RejectOnce).is_ok());
            }
            Interaction::AcpForm(_, reply) => {
                assert!(reply.send(stdio::FormAnswer::Decline).is_ok());
            }
            _ => panic!("unexpected request"),
        });
        let id = if replay { "audio" } else { "new" };
        let database = db.clone();
        let job = agent
            .start(
                move || Harness::open(database),
                key.clone(),
                id.into(),
                submission,
                |_| {},
            )
            .unwrap();
        let metrics = job.metrics();
        let result = job.wait().unwrap();
        match mode {
            "media" => {
                assert_eq!(result.stop, Stop::Replay);
                let history = Harness::open(&db).unwrap().history(&key).unwrap();
                assert_eq!(history.len(), 1);
                assert!(history[0].input.contains("audio/wav"));
                assert!(!history[0].input.contains("private-name"));
                assert!(!history[0].input.contains("UklGRg"));
            }
            "controls" => {
                let snapshot = metrics.snapshot();
                assert_eq!(snapshot.tools.completed, 1);
                assert_eq!(snapshot.context_used, Some(20));
                assert_eq!(snapshot.usage, vec![result.usage.unwrap()]);
                assert_eq!(result.controls.unwrap().options[0].name, "Model");
                assert_eq!(rx.iter().last().unwrap().state, Some(ToolState::Completed));
            }
            "policy" => assert_eq!(result.output, "no"),
            _ => assert_eq!(result.output, "decline"),
        }
        assert_eq!(
            fs::read_to_string(dir.join("events"))
                .unwrap()
                .matches("session/prompt")
                .count(),
            1
        );
    }
}
