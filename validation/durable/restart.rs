//! Exercise the exact same child-process boundaries for all three libraries.
use std::{fs, path::Path, process::Command};

fn worker(dir: &Path, phase: &str, dedup: bool, expected: i32) {
    let status = Command::new(env!("CARGO_BIN_EXE_worker"))
        .current_dir(dir)
        .arg(phase)
        .arg(if dedup { "dedup" } else { "plain" })
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(expected), "{phase}");
}

fn records(dir: &Path, file: &str) -> Vec<String> {
    match fs::read_to_string(dir.join(file)) {
        Ok(s) => s.lines().map(str::to_owned).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => panic!("{e}"),
    }
}

fn check(phase: &str, exit: i32, dedup: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let counts = || (records(dir, "requests").len(), records(dir, "writes").len());
    worker(dir, phase, dedup, exit);
    let initial = usize::from(phase != "before");
    assert_eq!(counts(), (initial, initial));
    // Durare replays unfinished steps. This test records that difference,
    // including the unsafe duplicate on an unprotected destination.
    let reexecutes = env!("CARGO_PKG_NAME") == "durable-check-durare";
    let pending = phase != "committed" && !reexecutes;
    worker(dir, "restart", dedup, if pending { 10 } else { 0 });
    if pending {
        assert_eq!(counts(), (initial, initial));
        worker(dir, "reconcile", dedup, 0);
    }
    let duplicate = usize::from(reexecutes && phase == "after");
    let expected = (1 + duplicate, 1 + if dedup { 0 } else { duplicate });
    assert_eq!(counts(), expected);
    worker(dir, "replay", dedup, 0);
    assert_eq!(
        counts(),
        expected,
        "completed result must replay without sending"
    );
    let keys = records(dir, "requests");
    assert!(!keys[0].is_empty());
    assert!(keys.iter().all(|k| k == &keys[0]));
    eprintln!(
        "{} {phase} dedup={dedup} pending={pending} calls={} writes={}",
        env!("CARGO_PKG_NAME"),
        expected.0,
        expected.1
    );
}

#[test]
fn before_external_write() {
    check("before", 81, false)
}
#[test]
fn after_external_write() {
    check("after", 82, false)
}
#[test]
fn after_external_write_with_receiver_dedup() {
    check("after", 82, true)
}
#[test]
fn after_commit() {
    check("committed", 83, false)
}

#[test]
fn changed_input_under_completed_id() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    worker(dir, "committed", false, 83);
    let durare = env!("CARGO_PKG_NAME") == "durable-check-durare";
    worker(dir, "changed", false, if durare { 0 } else { 11 });
    assert_eq!(records(dir, "requests").len(), 1);
    assert_eq!(records(dir, "writes").len(), 1);
}
