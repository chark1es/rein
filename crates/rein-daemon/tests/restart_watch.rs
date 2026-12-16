//! The Unix restart watcher, run as the real binary (ADR-161).
//!
//! A daemon restarting in place `exec`s its update and leaves a watcher,
//! started from the backup of the binary it ran (`reind.previous`), to put
//! that binary back if the update never says it serves. This runs that
//! watcher exactly as the daemon starts it, against an update that answers
//! `--version` and then dies.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use sha2::Digest as _;

fn sha256_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn executable(path: &Path, body: &[u8]) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn the_watcher_puts_the_previous_reind_back_when_the_update_dies_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    let real = std::fs::read(env!("CARGO_BIN_EXE_reind")).unwrap();
    let current = dir.path().join("reind");
    let previous = dir.path().join("reind.previous");
    let update =
        b"#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'reind 99.0.0'; exit 0; fi\nexit 3\n";
    executable(&current, update);
    executable(&previous, &real);

    // The daemon being watched: here a process that ends without saying it
    // serves, as an update that dies during startup does.
    let mut daemon = Command::new("sleep").arg("0.3").spawn().unwrap();
    let record = dir.path().join("host-update.json");
    let status = Command::new(&previous)
        .args(["__restart-watch", "--pid"])
        .arg(daemon.id().to_string())
        .arg("--current")
        .arg(&current)
        .args(["--target-version", "99.0.0", "--from-version"])
        .arg(env!("CARGO_PKG_VERSION"))
        .arg("--target-sha256")
        .arg(sha256_hex(update))
        .arg("--record")
        .arg(&record)
        .arg("--ready")
        .arg(dir.path().join("host-update-ready.json"))
        .args(["--timeout-secs", "30", "--", "--version"])
        .env("REIN_DATA_DIR", dir.path().join("data"))
        .env("REIN_LOG", "warn")
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
    let _ = daemon.wait();

    // Compared byte for byte: hashing a debug build twice takes long.
    assert!(
        std::fs::read(&current).unwrap() == real,
        "the previous reind is back at the install path"
    );
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    assert_eq!(record["targetVersion"], "99.0.0");
    assert_eq!(record["fromVersion"], env!("CARGO_PKG_VERSION"));

    // It started the previous version again with the daemon's arguments
    // (`--version` here, which prints and exits).
}
