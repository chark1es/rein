# syntax=docker/dockerfile:1.7

# rein-connect is the self-hostable relay. The daemon image is a separate
# concern (it needs harness binaries and a writable state directory), so this
# image ships only the relay process.
#
# The build is a normal Rust workspace build. Migrations are embedded by
# `sqlx::migrate!` at compile time, so the runtime image carries no source tree.

# The slim image: the full one adds 240 MB of development packages this build
# does not use, to every download and to CI's layer cache.
FROM rust:slim-bookworm AS builder

WORKDIR /src

# Install the pinned Rust toolchain in its own cached layer before copying
# Cargo.lock, so dependency bumps never re-download the toolchain or bloat the
# dependency cache layer.
COPY rust-toolchain.toml ./
RUN rustc --version

# Optimize the relay for size without thin-local LTO: cuts release build times
# ~1.6x (and keeps the BuildKit cache smaller) with an equivalent binary.
ARG CARGO_PROFILE_RELEASE_OPT_LEVEL=s
ARG CARGO_PROFILE_RELEASE_LTO=off

# Copy workspace manifests first so the third-party dependency layer stays
# cached across source-only edits to crates/. `.dockerignore` keeps `target/`
# and the UI out of context.
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates/rein-connect/Cargo.toml crates/rein-connect/Cargo.toml
COPY crates/rein-core/Cargo.toml crates/rein-core/Cargo.toml
COPY crates/rein-daemon/Cargo.toml crates/rein-daemon/Cargo.toml
COPY crates/rein-forge/Cargo.toml crates/rein-forge/Cargo.toml
COPY crates/rein-harness/Cargo.toml crates/rein-harness/Cargo.toml
COPY crates/rein-log-file/Cargo.toml crates/rein-log-file/Cargo.toml
COPY crates/rein-managed-policy/Cargo.toml crates/rein-managed-policy/Cargo.toml
COPY crates/rein-mcp/Cargo.toml crates/rein-mcp/Cargo.toml
COPY crates/rein-memory/Cargo.toml crates/rein-memory/Cargo.toml
COPY crates/rein-meter/Cargo.toml crates/rein-meter/Cargo.toml
COPY crates/rein-protocol/Cargo.toml crates/rein-protocol/Cargo.toml
COPY crates/rein-proxy/Cargo.toml crates/rein-proxy/Cargo.toml
COPY crates/rein-resources/Cargo.toml crates/rein-resources/Cargo.toml
COPY crates/rein-shell-env/Cargo.toml crates/rein-shell-env/Cargo.toml
COPY crates/rein-skills/Cargo.toml crates/rein-skills/Cargo.toml
COPY crates/rein-test-fixtures/Cargo.toml crates/rein-test-fixtures/Cargo.toml
COPY crates/rein-transport/Cargo.toml crates/rein-transport/Cargo.toml
COPY crates/rein-transport-wasm/Cargo.toml crates/rein-transport-wasm/Cargo.toml
COPY crates/rein-ts-noop/Cargo.toml crates/rein-ts-noop/Cargo.toml
COPY crates/rein-vault/Cargo.toml crates/rein-vault/Cargo.toml
COPY crates/rein-vt/Cargo.toml crates/rein-vt/Cargo.toml

# Pre-build rein-connect's third-party dependencies against empty stubs.
# Removing the stub workspace artifacts afterwards guarantees Cargo compiles
# the real sources once copied in below; `cargo clean` does it because where
# cargo keeps intermediate files is not stable (1.100 moved them). Keep the registry's `.crate` archives:
# Cargo needs them to resolve packages, so deleting them makes the final build
# download every crate again (checked with `cargo build --offline`).
RUN for dir in crates/*; do \
      mkdir -p "$dir/src" && : > "$dir/src/lib.rs"; \
    done \
    && printf 'fn main() {}\n' > crates/rein-connect/src/main.rs \
    && printf 'fn main() {}\n' > crates/rein-daemon/src/main.rs \
    && mkdir -p crates/rein-mcp/src/bin crates/rein-test-fixtures/src/bin \
    && printf 'fn main() {}\n' > crates/rein-mcp/src/bin/mcp_fixture.rs \
    && printf 'fn main() {}\n' > crates/rein-test-fixtures/src/bin/agy_fixture.rs \
    && cargo build --release --locked -p rein-connect \
    && cargo clean --release --locked -p rein-ts-noop -p rein-protocol -p rein-core -p rein-skills -p rein-connect \
    && rm -rf target/release/incremental \
              crates/rein-ts-noop/src crates/rein-protocol/src crates/rein-core/src crates/rein-skills/src \
              crates/rein-connect/src

# Copy only the workspace crates rein-connect compiles (ts-noop, protocol, core,
# skills, connect). rein-skills uses rein-core's SQLite store settings, so a crate left
# as a stub here fails the final build with "cannot find function".
COPY crates/rein-ts-noop ./crates/rein-ts-noop
COPY crates/rein-protocol ./crates/rein-protocol
COPY crates/rein-core ./crates/rein-core
COPY crates/rein-skills ./crates/rein-skills
COPY crates/rein-connect ./crates/rein-connect

# Copy the finished binary out and drop workspace build intermediates from this
# layer so BuildKit `mode=max` cache exports only upload the ~27 MB binary diff
# instead of ~200 MB of throwaway workspace rlibs on every commit.
RUN cargo build --release --locked -p rein-connect \
    && mkdir -p /out \
    && cp target/release/rein-connect /out/rein-connect \
    && cargo clean --release --locked -p rein-ts-noop -p rein-protocol -p rein-core -p rein-skills -p rein-connect

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home rein

COPY --from=builder /out/rein-connect /usr/local/bin/rein-connect

USER rein
EXPOSE 8787

# `REIN_CONNECT_BIND` is what the process reads. The public URL, database URL,
# KEK and providers are deployment configuration and intentionally have no
# compiled-in defaults (ADR-018).
ENV REIN_CONNECT_BIND=0.0.0.0:8787
ENV RUST_LOG=rein_connect=info,tower_http=info

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8787/healthz || exit 1

ENTRYPOINT ["rein-connect"]
