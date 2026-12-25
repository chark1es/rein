//! Build metadata the daemon needs at compile time.

fn main() {
    // Rust does not expose the target triple to library code, and a daemon
    // updating itself must pick the archive built for the exact target
    // (glibc, musl and the Apple universal build differ).
    let target = std::env::var("TARGET").expect("Cargo always sets TARGET");
    println!("cargo:rustc-env=REIN_TARGET={target}");
    // Cargo runs this once per target by itself. Watch nothing else: a build
    // script that runs again recompiles the whole crate, and watching TARGET
    // did that whenever a caller's environment had a variable of that name.
    // `main.rs` reads the updater key and the repository on its own.
    println!("cargo:rerun-if-changed=build.rs");
}
