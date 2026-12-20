// Compiled only in the temporary ForgeDesk copy. Run this test in its own process.
#[test]
fn turnforge_desktop_usage() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let writer = file.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.try_clone().unwrap())
        .finish();

    tracing::subscriber::with_default(subscriber, || {
        tracing::info_span!("desktop_codex")
            .in_scope(super::catalog_and_dispatch_respect_selection_and_usage);
        tracing::info_span!("desktop_acp").in_scope(configuration_and_tool_events_are_confirmed);
    });

    let log = fs::read_to_string(file.path()).unwrap();
    let rows: Vec<_> = log
        .lines()
        .filter(|line| line.contains("turnforge::runtime") && line.contains("operation=\"usage\""))
        .collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows.iter()
            .all(|r| r.contains("runtime.turn") && !r.contains("inspect"))
    );
    assert!(
        rows[..2]
            .iter()
            .all(|r| r.contains("desktop_codex:runtime.turn") && !r.contains("desktop_acp"))
    );
    assert!(rows[2].contains("desktop_acp:runtime.turn") && !rows[2].contains("desktop_codex"));
    assert!(rows[0].contains("scope=\"turn\"") && rows[0].contains("total_tokens=500"));
    assert!(rows[0].contains("context_used=25") && rows[0].contains("context_limit=200"));
    // A restored Codex thread has no known baseline for this turn.
    assert!(rows[1].contains("context_used=25") && !rows[1].contains("total_tokens="));
    assert!(rows[2].contains("scope=\"session\"") && rows[2].contains("total_tokens=25"));
    assert!(rows[2].contains("context_used=20") && rows[2].contains("context_limit=128"));
}
