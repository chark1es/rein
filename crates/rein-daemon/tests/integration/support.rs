//! Helpers that several of these modules need.

use std::path::PathBuf;
use std::sync::OnceLock;

/// The `agy-fixture` ACP peer, built on demand from its own test-only crate.
///
/// The fixture is deliberately not a binary of this package: that would make
/// `cargo run -p rein-daemon` ambiguous and ship a test peer with every build
/// and install. Cargo builds it into the tests' own target directory and
/// prints the executable path in its JSON output, so nothing here guesses a
/// profile or a target layout.
pub fn acp_fixture() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("REIN_AGY_FIXTURE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    static BINARY: OnceLock<Option<PathBuf>> = OnceLock::new();
    BINARY.get_or_init(build_acp_fixture).clone()
}

/// The message a test prints when the fixture cannot be built.
///
/// A checkout without Cargo on `PATH` (or with a broken build) skips the
/// end-to-end tests instead of failing them: the fixture is a test aid, not a
/// product binary, and a missing one says nothing about the daemon.
pub fn skip_without_acp_fixture() {
    eprintln!(
        "skipping: the ACP fixture could not be built (cargo is unavailable on PATH or the build failed)"
    );
}

/// Where the fixture is built, kept between runs so only the first one compiles.
///
/// Cargo's tmp directory belongs to one target dir, and Cargo names it only
/// while compiling the tests, not while running them. The checkout is part of
/// the name too, so two checkouts that share a target dir still cannot rebuild
/// each other's fixture between a path lookup and its launch.
fn acp_fixture_target_dir() -> PathBuf {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    env!("CARGO_MANIFEST_DIR").hash(&mut hasher);
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("agy-fixture-build-{:016x}", hasher.finish()))
}

/// Cargo, for a build started from inside a test.
///
/// `cargo test` describes this package to its tests in `CARGO_PKG_*`,
/// `CARGO_MANIFEST_*` and `OUT_DIR`. `ring` rebuilds, with everything above it,
/// when those change, so a nested build must not inherit them.
pub fn cargo() -> std::process::Command {
    let program = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = std::process::Command::new(program);
    command.env_remove("OUT_DIR");
    for (name, _) in std::env::vars_os() {
        let described = name.to_str().is_some_and(|name| {
            name.starts_with("CARGO_PKG_") || name.starts_with("CARGO_MANIFEST_")
        });
        if described {
            command.env_remove(name);
        }
    }
    command
}

fn build_acp_fixture() -> Option<PathBuf> {
    let output = cargo()
        .args([
            "build",
            "--package",
            "rein-test-fixtures",
            "--bin",
            "agy-fixture",
            "--manifest-path",
        ])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .args(["--target-dir"])
        .arg(acp_fixture_target_dir())
        .args(["--message-format=json"])
        .output()
        .ok()?;
    if !output.status.success() {
        eprintln!(
            "skipping: cargo could not build the ACP fixture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if message.get("reason").and_then(serde_json::Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        if message
            .get("target")
            .and_then(|target| target.get("name"))
            .and_then(serde_json::Value::as_str)
            != Some("agy-fixture")
        {
            continue;
        }
        return message
            .get("executable")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from);
    }
    eprintln!(
        "skipping: cargo did not report the ACP fixture's executable: {}",
        stdout.lines().take(5).collect::<Vec<_>>().join("\n")
    );
    None
}

/// Writes an executable stand-in CLI.
///
/// The write happens in a short-lived child process, so this test process never
/// holds the script open while another test thread forks: `ETXTBSY` needs the
/// descriptor in the process that forks.
#[cfg(unix)]
pub fn write_executable(path: &std::path::Path, body: impl AsRef<[u8]>) {
    use std::io::Write as _;

    let staged = path.with_extension("staged");
    let mut writer = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("rein-test-script")
        .arg(&staged)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("start the script writer");
    writer
        .stdin
        .take()
        .expect("the writer's stdin")
        .write_all(body.as_ref())
        .expect("write the test script body");
    assert!(
        writer.wait().expect("the writer exiting").success(),
        "the test script writer failed"
    );
    std::fs::rename(&staged, path).expect("install the test script");
}
