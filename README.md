# rein

A cross-harness, cross-machine control surface for coding agents.

rein is one instrument for every agent you run: Claude Code, Codex, OpenCode, Antigravity, any
local ACP command ([docs/acp.md](docs/acp.md)) and whatever comes next, on this machine or another
one. The desktop, mobile and browser clients are
pure views over a single Rust daemon and one typed WebSocket protocol. The browser client is
also hosted: a relay serves the web app at `/app/` (for example `https://rein.spwnd.dev/app/`),
where you sign in with your rein-connect account and use your computers as on the desktop.

> **Status: v2.8.1.** The daemon, the typed protocol, the Noise transport,
> the relay, MCP sharing, skills, metering, forges and packaging are implemented and tested; the
> desktop, mobile and browser clients are pure views over the daemon. One path is deliberately
> not implemented yet; see [Known limits](#known-limits). The detailed history is in
> [CHANGELOG.md](CHANGELOG.md).

**Documentation:** [docs/README.md](docs/README.md) lists every guide, by what it is for.

> **rein was called h4rn up to 1.3.** Updating an h4rn install keeps its data, settings, pairings
> and sign-ins; [ADR-066](docs/decisions.md) lists what carries over and how, and
> [docs/self-hosting.md](docs/self-hosting.md) covers an h4rn relay deployment.

## What is here

| Path | What it is |
|---|---|
| `crates/rein-protocol` | The wire contract: IDs, client/server frames, events, projections, PTY framing. TypeScript is generated from it. |
| `crates/rein-core` | The thread lifecycle (ADR-056: Pinned, Active, Working, Snoozed, Settled), thread projections, event store (SQLite + in-memory). |
| `crates/rein-harness` | The async `Harness`/`HarnessSession` trait, normalized harness events, and a `FakeHarness` for tests. |
| `crates/rein-daemon` | The process that owns threads, sessions, files, terminals, MCP, skills, proxy routing and the local store. |
| `crates/rein-connect` | The self-hostable relay (axum + Postgres): OIDC/DPoP auth, pairing scopes, enrollment and skill/usage sync. |
| `crates/rein-transport` | Noise end-to-end encrypted multipath transport: session layer, path selection and relay connector (ADR-009/010/031/032). |
| `crates/rein-transport-wasm` | `wasm-bindgen` facade over the same transport for the browser. |
| `crates/rein-vt` | Terminal (VT) handling for PTY output. |
| `crates/rein-mcp`, `rein-skills` | The in-tree MCP hub with cross-machine sharing, and skill bundles with registry sync. |
| `crates/rein-proxy`, `rein-meter` | CLIProxyAPI routing and failover, and the durable usage ledger. |
| `crates/rein-memory` | Cross-harness memory: the `memory.db` store with FTS5 search, ranking, budgets, the `<rein_memory>` renderer and secret refusal. |
| `crates/rein-vault` | The account vault key and the end-to-end-encrypted vault records synced through `rein-connect` (ADR-248). |
| `crates/rein-forge` | Forge integration (branches, pull requests, issues). |
| `crates/rein-test-fixtures` | Test-only harness peers for the integration tests. |
| `apps/ui` | React 19 + Vite + Tailwind v4 view; UI SDK components behind shadcn-style wrappers, design tokens from `DESIGN.md`. |
| `apps/desktop`, `apps/mobile` | Tauri v2 shells. Excluded from the Cargo workspace; they consume `apps/ui/dist`. |
| `apps/web` | The hosted web app: the UI built for `/app/`, which a relay serves beside its website (ADR-098). |
| `apps/site` | The website: landing page, privacy policy and a live demo (ADR-071; [apps/site/README.md](apps/site/README.md)). |
| `deploy/` | `rein-connect` container image and compose files. |
| `design/` | The approved Quiet native prototype and the brand mark sources. |
| `docs/` | Guides and decisions; start at [docs/README.md](docs/README.md). |

Product intent is in [PRODUCT.md](PRODUCT.md), the design system in [DESIGN.md](DESIGN.md), and
architecture decisions in [docs/decisions.md](docs/decisions.md). Every other guide is listed in
[docs/README.md](docs/README.md).

## Known limits

- **A subagent runs only on its parent's host.** The protocol can name another
  host, but `spawn_subagent` with one fails with `Unsupported` before creating a
  thread; the Delegate dialog lists other online hosts but disables them with
  that reason ([docs/subagents.md](docs/subagents.md)).

## Prerequisites

- Rust `1.100.1` (pinned by `rust-toolchain.toml`) with `clippy` and `rustfmt`.
- Bun `1.5.0` (`packageManager` in `package.json`).
- Linux desktop builds additionally need WebKitGTK 4.1 and Tauri's system packages.
- Android/iOS builds need the Tauri mobile toolchain and SDKs.

## Quickstart

```sh
bun install

# Rust
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# UI
bun run --cwd apps/ui dev        # http://127.0.0.1:1420
bun run --cwd apps/ui build

# Shells
bun run desktop                  # tauri dev against apps/ui
bun run web                      # build the hosted web app into apps/web/dist (served at /app/)
```

## Background daemon

Build and install `reind` outside the build directory, then let it manage its
own per-user service and updates:

```sh
cargo build --release -p rein-daemon
install -m 0755 target/release/reind ~/.local/bin/reind   # Linux/macOS

reind name                 # this computer's name on every device
reind name "Big box"       # rename it; --reset goes back to the host name
reind service install      # log-in service; idempotent
reind service status       # installed / active / enabled
reind service restart
reind service logs
reind service uninstall    # keeps the data directory

reind update --check       # current vs latest release
reind update               # signed update; restarts the service
```

The service runs as your user, not root, because the agents it supervises need
your credentials. On Linux, `service status` says when lingering is off and
prints the `loginctl enable-linger` command to keep the daemon running after
logout. On Windows the task is named per account (`rein-<user>`), `status`
reports `enabled: unknown`, and `logs` prints guidance because the task has no
console. Development builds have no updater key, so `reind update` refuses to
self-update and prints the manual steps; release builds require a minisign
signature over `SHA256SUMS` before replacing the binary, hold a per-installation
lock while they do it, and refuse while a turn is running (or while a daemon
cannot be checked) unless you pass `--force`. The busy check follows the
registered service's own endpoint, starting with a `--bind` in its command line
and then its `REIN_BIND`, not the `--bind` of the update command.
A rollback backup is staged and renamed into place, so a failed publication
leaves the previous one usable, and `--rollback` refuses a backup that is
missing, empty or damaged. If a turn starts
after the new binary is installed but before the restart, the update keeps the
binary and asks you to run `reind service restart` when the turn finishes.

## Protocol bindings

`rein-protocol` is the single source of truth. TypeScript under `apps/ui/src/gen/` is generated,
committed, and never edited by hand:

```sh
cargo test -p rein-protocol      # regenerate
./scripts/check-bindings.sh      # fail if the working tree differs
```

CI runs the same check on every push, and on every pull request that touches Rust or the generated
bindings.

## Verification

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd apps/ui
bun run typecheck
bun run lint
bun run test
bun run build

node ../../scripts/check-doc-links.mjs   # no broken Markdown links
```

## Relay

```sh
cd deploy
docker compose up --build
curl http://127.0.0.1:8787/healthz
```

## License

MIT. See [LICENSE](LICENSE).
