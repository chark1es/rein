//! Build metadata the daemon needs at compile time.

fn main() {
    // Rust does not expose the target triple to library code, and a daemon
    // updating itself must pick the archive built for the exact target
    // (glibc, musl and the Apple universal build differ).
    let target = std::env::var("TARGET").expect("Cargo always sets TARGET");
    println!("cargo:rustc-env=REIN_TARGET={target}");
    // Keep this list to values the library itself needs: a build script that
    // runs again recompiles the whole crate. `main.rs` reads the updater key
    // and the repository on its own.
    println!("cargo:rerun-if-env-changed=TARGET");
}
