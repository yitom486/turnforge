//! The external counter and the engine database have independent commit points.
//! Each worker uses an isolated directory made by the parent test.
use std::{
    fs::{self, OpenOptions},
    io::Write,
    process,
};

pub fn phase() -> String {
    std::env::args().nth(1).expect("run via the restart test")
}

pub fn input() -> &'static str {
    if phase() == "changed" {
        "different"
    } else {
        "fixture"
    }
}

pub fn deduplicates() -> bool {
    std::env::args().nth(2).as_deref() == Some("dedup")
}

fn append(path: &str, key: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{key}").unwrap();
    file.sync_all().unwrap();
}

pub fn send(key: &str) -> String {
    if phase() == "before" {
        process::exit(81)
    }
    append("requests", key);
    if !deduplicates() || !applied(key) {
        append("writes", key);
    }
    if phase() == "after" {
        process::exit(82)
    }
    "receipt-42".into()
}

pub fn applied(key: &str) -> bool {
    match fs::read_to_string("writes") {
        Ok(contents) => contents.lines().any(|entry| entry == key),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("cannot verify receipt: {e}"),
    }
}

pub fn committed(receipt: &str) {
    assert_eq!(receipt, "receipt-42");
    if phase() == "committed" {
        process::exit(83)
    }
}
