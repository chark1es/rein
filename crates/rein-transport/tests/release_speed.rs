//! Release builds keep the transport's encryption fast.
//!
//! `Cargo.toml` builds rein's largest crates for size (`opt-level = "s"`),
//! which compiles them sooner. Built that way, the third-party crates behind
//! ChaCha20-Poly1305 sealed records about 11 times slower on x86-64.
//!
//! The plain test checks the setting. The ignored one measures the result; run
//! it after a change to the release profile, the toolchain or those crates:
//!
//! ```sh
//! CARGO_PROFILE_RELEASE_LTO=off \
//!   cargo test --release -p rein-transport --test release_speed -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use rein_transport::keys::DeviceIdentity;
use rein_transport::noise::{Handshake, HandshakeConfig, RekeyLimits, SecureChannel};

/// A floor between a good build and a slow one on x86-64 with AVX2: about 850
/// MB/s against 78 on the machine it was set on. Only checked there.
const MIN_SEAL_MB_PER_S: f64 = 200.0;

/// The crates `Cargo.toml` may build for size. Never a third-party one: which
/// of them the encryption's speed depends on is not predictable. Nor one the
/// browser wasm contains, since that changes the committed file.
const MAY_BE_SMALL: &[&str] = &[
    "rein-connect",
    "rein-core",
    "rein-daemon",
    "rein-forge",
    "rein-harness",
    "rein-mcp",
    "rein-memory",
    "rein-proxy",
    "rein-skills",
];

#[test]
fn only_reins_own_crates_are_built_for_size() {
    let manifest: toml::Table = include_str!("../../../Cargo.toml").parse().unwrap();
    let Some(release) = manifest.get("profile").and_then(|all| all.get("release")) else {
        return; // Cargo's default builds everything for speed.
    };
    let for_speed = |profile: &toml::Value| {
        profile
            .get("opt-level")
            .is_none_or(|level| level.as_integer() == Some(3))
    };
    assert!(
        for_speed(release),
        "[profile.release] opt-level reaches every third-party crate; see docs/performance.md"
    );
    let packages = release.get("package").and_then(toml::Value::as_table);
    for (name, profile) in packages.into_iter().flatten() {
        assert!(
            MAY_BE_SMALL.contains(&name.as_str()) || for_speed(profile),
            "{name} must be built for speed; see docs/performance.md"
        );
    }
}

/// Whether [`MIN_SEAL_MB_PER_S`] applies to this processor.
fn has_known_floor() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

fn sender() -> SecureChannel {
    let client = DeviceIdentity::generate().unwrap();
    let daemon = DeviceIdentity::generate().unwrap();
    let session_id = [7u8; 16];
    let (mut initiator, hello) = Handshake::start_initiator(&HandshakeConfig {
        session_id: &session_id,
        local_static: client.noise_secret(),
        remote_static: Some(&daemon.public().noise_public),
        psk: None,
    })
    .unwrap();
    let mut responder = Handshake::start_responder(&HandshakeConfig {
        session_id: &session_id,
        local_static: daemon.noise_secret(),
        remote_static: None,
        psk: None,
    })
    .unwrap();
    let reply = responder.read(&hello).unwrap().unwrap();
    initiator.read(&reply).unwrap();
    initiator.into_channel(RekeyLimits::default()).unwrap()
}

#[test]
#[ignore = "measures speed; needs a release build (see the module docs)"]
fn sealing_runs_at_full_speed() {
    let mut channel = sender();
    let record = vec![0x5a_u8; 65_000];
    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        let sealing = Instant::now();
        std::hint::black_box(channel.seal(&record).unwrap());
        times.push(sealing.elapsed());
    }
    // The median, so a busy machine's pauses do not count.
    times.sort();
    let median = times[times.len() / 2];
    let speed = record.len() as f64 / median.as_secs_f64() / 1e6;
    println!("sealing 65 KB records: {speed:.0} MB/s");
    assert!(
        !has_known_floor() || speed > MIN_SEAL_MB_PER_S,
        "sealing ran at {speed:.0} MB/s; expected over {MIN_SEAL_MB_PER_S:.0} in a release build"
    );
}
