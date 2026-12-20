//! Only declare this when the destination actually enforces the supplied key.
use std::{fs, process::Command};

#[test]
fn declaring_receiver_support_changes_recovery_policy() {
    let tmp = tempfile::tempdir().unwrap();
    for (phase, code) in [("after", 82), ("restart", 0), ("replay", 0)] {
        let result = Command::new(env!("CARGO_BIN_EXE_worker"))
            .current_dir(tmp.path())
            .args([phase, "dedup", "declared"])
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(code));
    }
    let log = fs::read_to_string(tmp.path().join("requests")).unwrap();
    let writes = fs::read_to_string(tmp.path().join("writes")).unwrap();
    assert_eq!(writes.lines().count(), 1);
    assert_eq!(log, writes.repeat(2));
}
