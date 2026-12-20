#[test]
fn turnforge_isolated_interactions() {
    use turnforge::{Harness, State};
    // Both peers return the same native session ID and get the same request ID.
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("shared.sqlite");
    let workspace_a = tempfile::tempdir().unwrap();
    let workspace_b = tempfile::tempdir().unwrap();
    let mut a = request(
        workspace_a.path(),
        "shared",
        r#"{"toolCall":{"toolCallId":"x","title":"test"},"options":[{"name":"Once","optionId":"yes","kind":"allow_once"}]}"#,
        "review-cancel",
    );
    let mut b = request(workspace_b.path(), "shared", "language?", "forms");
    a.db = db.clone();
    b.db = db.clone();
    let (key_a, key_b) = (a.key.clone(), b.key.clone());
    let review = start(a);
    let mut card = None;
    wait_for(|| {
        card = review.progress().approval;
        card.is_some()
    });
    let answer = start(b);
    let mut form = None;
    wait_for(|| {
        form = answer.progress().form;
        form.is_some()
    });
    let form = form.unwrap();
    review.cancel();
    assert!(done(review).unwrap_err().contains("已停止"));
    assert!(card.unwrap().respond.send(Some("yes".into())).is_err());
    let q = &form.fields[0];
    let value = q.value("ja".into()).unwrap().unwrap();
    assert!(
        form.reply
            .send(Some([(q.id.clone(), value)].into_iter().collect()))
            .is_ok()
    );
    assert_eq!(done(answer).unwrap(), "accept");
    let h = Harness::open(&db).unwrap();
    assert_eq!(h.status(&key_a, "shared").unwrap(), Some(State::Cancelled));
    assert!(h.history(&key_a).unwrap().is_empty());
    let history = h.history(&key_b).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].input, "language?");
    assert_eq!(history[0].output, "accept");
    for path in [workspace_a.path(), workspace_b.path()] {
        assert_eq!(
            fs::read_to_string(path.join("events"))
                .unwrap()
                .matches("session/prompt")
                .count(),
            1
        );
    }
}
