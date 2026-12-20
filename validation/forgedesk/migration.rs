// Appended only to a temporary copy of ForgeDesk's acp_tests.rs.
#[test]
fn turnforge_upgrade() {
    use crate::agent::dispatch::{enqueue, identity};
    use turnforge::{Harness, State};

    let root = std::path::PathBuf::from(std::env::var_os("FORGEDESK_MIGRATION_DIR").unwrap());
    let seed = match std::env::var("FORGEDESK_MIGRATION_STAGE").unwrap().as_str() {
        "seed" => true,
        "reopen" => false,
        _ => panic!("unexpected migration stage"),
    };
    if seed {
        for name in ["codex", "acp", "ambiguous", "missing", "empty", "media"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::write(root.join("codex/mode"), "desk-read").unwrap();
    }

    // Keep the same database, trusted program paths, workspace and topic across processes.
    let db = root.join("sessions.sqlite");
    let make = |name: &str, id: &str, input: &str| {
        let path = root.join(name);
        let mut r = request(&path, id, input, "ok");
        r.db = db.clone();
        if name == "empty" {
            r.acp.as_mut().unwrap().args[1] = "legacy".into();
        }
        let topic = "00000001760000000000-00000000-0000-4000-8000-000000000001";
        let workspace = Workspace::open(&path).unwrap();
        r.key = if name == "codex" {
            r.acp = None;
            r.program = fixture();
            workspace.key(topic)
        } else {
            workspace.key(&format!("{topic}~peer"))
        };
        r
    };
    let first = make("acp", "a", "refuse");
    let key = first.key.clone();
    let profile = identity(&first.program, "peer", &first.acp.as_ref().unwrap().args);
    let pending = make("ambiguous", "lost", "disconnect");
    let pending_key = pending.key.clone();
    let log = |name: &str| {
        let file = if name == "codex" { "log" } else { "events" };
        fs::read_to_string(root.join(name).join(file)).unwrap()
    };
    if seed {
        assert!(!db.exists());
        assert_eq!(done(start(make("codex", "one", "early"))).unwrap(), "abc");
        assert!(done(start(first)).unwrap().contains("拒绝"));
        assert!(
            done(start(make("empty", "zero", "no message")))
                .unwrap()
                .contains("未返回文本")
        );
        let mut media = make("media", "audio", "listen");
        media.acp.as_mut().unwrap().args[1] = "media".into();
        let sample = root.join("media/private-name.wav");
        fs::write(&sample, b"RIFF\x04\0\0\0WAVE").unwrap();
        media.attachment = Some(crate::attachment::Attachment::read(&sample).unwrap());
        fs::write(sample, "replaced after snapshot").unwrap();
        assert!(done(start(media)).unwrap().contains("UklGRgQAAABXQVZF"));
        for id in ["b", "c"] {
            enqueue(&db, &key, &profile, id, id).unwrap();
        }
        assert!(done(start(pending)).is_err());
        assert_eq!(
            done(start(make("missing", "before", "saved"))).unwrap(),
            "你好saved"
        );
        fs::rename(
            root.join("missing/session"),
            root.join("missing/unavailable"),
        )
        .unwrap();
        assert_eq!(
            Harness::open(&db)
                .unwrap()
                .status(&pending_key, "lost")
                .unwrap(),
            Some(State::Sent)
        );
        return;
    }

    assert!(db.is_file());
    let h = Harness::open(&db).unwrap();
    let empty_before = log("empty");
    assert!(
        done(start(make("empty", "zero", "no message")))
            .unwrap()
            .contains("未返回文本")
    );
    assert_eq!(log("empty"), empty_before);
    let history = h.history(&key).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].request, "a");
    assert!(history[0].output.contains("拒绝"));
    // Reject wrong inputs or changed ACP arguments even for an existing receipt.
    let initial = log("acp");
    assert_eq!(done(start(first)).unwrap(), history[0].output);
    assert!(done(start(make("acp", "a", "different"))).is_err());
    let mut changed = make("acp", "a", "refuse");
    changed.acp.as_mut().unwrap().args.push("--other".into());
    assert!(done(start(changed)).is_err());
    let next = |id| done(Job::launch(make("acp", id, ""), true).unwrap().0);
    assert!(next("c").is_err());
    for id in ["b", "c"] {
        assert_eq!(h.status(&key, id).unwrap(), Some(State::Queued));
    }
    assert_eq!(log("acp"), initial);
    assert_eq!(next("b").unwrap(), "你好b");
    assert_eq!(next("c").unwrap(), "你好c");
    assert_eq!(log("acp").matches("session/new").count(), 1);
    assert_eq!(log("acp").matches("session/load").count(), 2);
    assert_eq!(log("acp").matches("session/prompt").count(), 3);

    let before = log("codex");
    assert_eq!(done(start(make("codex", "one", "early"))).unwrap(), "abc");
    assert_eq!(log("codex"), before);
    assert_eq!(
        done(start(make("codex", "two", "second"))).unwrap(),
        "second"
    );
    assert_eq!(log("codex").matches("thread/start").count(), 1);
    assert_eq!(log("codex").matches("thread/resume").count(), 1);
    assert_eq!(log("codex").matches("turn/start").count(), 2);

    let before = log("ambiguous");
    assert!(done(start(pending)).is_err());
    assert!(done(start(make("ambiguous", "new", "retry"))).is_err());
    assert_eq!(log("ambiguous"), before);
    assert!(h.pending(&pending_key).unwrap().unwrap().dispatched);
    assert!(h.history(&pending_key).unwrap().is_empty());

    let missing = make("missing", "after", "never send");
    let missing_key = missing.key.clone();
    assert!(done(start(missing)).is_err());
    assert_eq!(log("missing").matches("session/load").count(), 1);
    assert_eq!(log("missing").matches("session/new").count(), 1);
    assert_eq!(log("missing").matches("session/prompt").count(), 1);
    assert_eq!(h.status(&missing_key, "after").unwrap(), None);
    assert_eq!(h.history(&missing_key).unwrap().len(), 1);
}
