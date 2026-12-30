# Releasing rein

A release is one semver tag. Pushing `v*` runs
[`.github/workflows/release.yml`](../.github/workflows/release.yml), which builds
the desktop, daemon and any required mobile apps, attaches artifacts and
checksums to a GitHub release, and pushes the multi-arch relay image.
A maintainer submits the generated package-manager manifests by hand.

Only a pushed tag publishes a full release. The same workflow runs as a **dry run** on a pull
request that changes it, `deploy/Dockerfile` or `packaging/`, and from
**Run workflow** (`workflow_dispatch`): it builds the matrix unsigned
(no secret reaches a dry run, whichever branch it runs from), builds both relay
image architectures without pushing, renders the package manifests and
`SHA256SUMS` from the bundles, and keeps them as the `release-dry-run` workflow
artifact. It creates no release and pushes, uploads or submits nothing. On a pull
request it leaves out the phone apps, or the relay image, when the pull request
touches none of their inputs, and leaves the iOS app to CI, which builds the same
simulator app, unless the pull request changes how a release builds it.
**Run workflow** always builds everything.

The workflow and the scripts under [`packaging/`](../packaging/README.md) are the
only release machinery. Nothing here needs a local toolchain except for the
verification builds in §8.

## 1. What a tag produces

| Target | Artifacts |
|---|---|
| Windows (`x86_64-pc-windows-msvc`) | `rein_<version>_x64_en-US.msi`, `rein_<version>_x64-setup.exe` (NSIS), updater `.sig` files when signing is configured |
| macOS Apple silicon (`aarch64-apple-darwin`) | `rein_<version>_aarch64.dmg`, updater bundle `rein_aarch64.app.tar.gz` (+ `.sig`) |
| macOS Intel (`x86_64-apple-darwin`) | `rein_<version>_x64.dmg`, updater bundle `rein_x64.app.tar.gz` (+ `.sig`) |
| Linux (`x86_64-unknown-linux-gnu`) | `rein_<version>_amd64.AppImage`, `rein_<version>_amd64.deb`, updater `.sig` files |
| Updater manifest | `latest.json` naming every platform's signed bundle, when signing is configured (not on pre-releases) |
| Daemon Linux glibc | `reind-v<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Daemon Linux arm64 | `reind-v<version>-aarch64-unknown-linux-gnu.tar.gz` |
| Daemon Linux musl | `reind-v<version>-x86_64-unknown-linux-musl.tar.gz` (static) |
| Daemon macOS | `reind-v<version>-universal-apple-darwin.tar.gz` |
| Daemon Windows | `reind-v<version>-x86_64-pc-windows-msvc.zip` |
| Daemon, h4rn 1.x names | `h4rnd-v<version>-<target>.{tar.gz,zip}` for each target above: the same binary, named `h4rnd`, so `h4rnd update` on h4rn 1.x finds it (ADR-066) |
| Android | `app-release.aab` (Play) and `app-release.apk` (GitHub release) |
| iOS | `rein-<run>.ipa` when Apple signing secrets are present; unsigned runs compile the simulator target instead |
| Relay image | `ghcr.io/<owner>/rein-connect:<version>`, `:latest` and `:sha-<commit>` for `linux/amd64` and `linux/arm64` |
| Manifests | `packaging-manifests.tar.gz` with winget, Homebrew cask and AUR files |
| Checksums | `SHA256SUMS` covering every other asset, plus `SHA256SUMS.sig` when the updater key is set |

macOS desktop bundles were one universal DMG up to 1.2.0 and are now one per
architecture, each signed and notarised by its own job. Installed universal
apps keep updating: they look up `darwin-aarch64` or `darwin-x86_64` in
`latest.json` and move to that architecture's bundle. The standalone daemon
stays universal: two jobs build the halves in parallel and a third lipos them
into the same `universal-apple-darwin` archive `reind update` downloads.

The publish job writes `latest.json` once, from every platform's `.sig`
(`packaging/scripts/generate-latest-json.sh`), in the format `tauri-action`
writes, with tag-specific download URLs. It fails if any of `darwin-aarch64`,
`darwin-x86_64`, `windows-x86_64` or `linux-x86_64` has no signed bundle, so a
release cannot strand one platform's installs. (The desktop jobs used to
rewrite `latest.json` one after another, which two macOS jobs finishing
together could race.)

Each `reind` archive also contains `README.txt` and the platform service files
(`contrib/reind.service` for systemd, `contrib/dev.rein.reind.plist` for
launchd, or the two Windows scheduled-task scripts). Every archive has a
sibling `.sha256`.

When `TAURI_SIGNING_PRIVATE_KEY` is set, the publish job signs `SHA256SUMS`
with that minisign key and uploads `SHA256SUMS.sig`. `reind update` requires
that signature; a release built without the key can still be installed by hand
but refuses to self-update.

Draft releases are created first, so a failed matrix leaves a draft rather than
a half-public release. `publish` only flips the release to public after desktop,
daemon, relay-image and any required mobile builds succeed. The job waits for
the stores to accept the uploads, but not for Apple to process the build: that
takes 10 to 25 minutes, and `ios-distribute` waits for it on a Linux runner
while the release goes out. If that job fails, re-run it; if Apple rejected the
build itself, set `FORCE_MOBILE_BUILD` for the next tag, because this release
has already recorded its runtime as reusable. A failed upload blocks publication only when the release would
record a reusable runtime. Stable builds without updater keys record `disabled` instead.

### When the phone apps build

Stable tags with the same `mobile-runtime.txt` fingerprint as the latest
stable release skip both phone builds and store submissions. They keep the
previous Android downloads and ship the new interface over the air. The first
stable release with this workflow, native changes, or missing updater keys
trigger full phone builds. To request one for a specific release, set the
Actions repository variable `FORCE_MOBILE_BUILD` to the exact tag (such as
`v2.9.0`) before pushing it. Pre-release tags still build both apps, and so do
dry runs that can affect them.

Compatible changes on `main` also publish after CI without a version bump
or a release tag. See [phone interface updates](mobile-ota.md#publishing).

### Build time

The jobs run in parallel; the macOS builds are split per architecture. Each
`desktop` job builds the daemon twice from one target directory: the sidecar,
without the updater key, and then the standalone daemon with it. Only
`crates/rein-daemon/src/main.rs` reads the key, so the second build recompiles
that file and links again. `check-updater-key.sh` fails the job if the key ends
up in the wrong one. The `daemon` jobs build the two targets no desktop bundle
ships (arm64 Linux and musl). The relay image builds each architecture natively
(`ubuntu-24.04` and `ubuntu-24.04-arm`, no QEMU), pushes it by digest, and a
merge job tags the multi-arch index. Release jobs restore Rust caches that
[`release-cache.yml`](../.github/workflows/release-cache.yml) saves from main
(a tag can only read its own and the default branch's caches); the amd64 relay
leg restores the layer cache CI writes on main. `release-cache.yml` runs when the
manifests, lock files or toolchain change on main, weekly, and by hand, and
starts only the jobs whose entry is missing or out of date
(`scripts/release-cache-plan.py`). If the merge before a tag changed
dependencies, tagging after that run finishes gives the fastest release; tagging
sooner only means more compiling. Release jobs never save caches, and no rein
crate is ever cached, so nothing carrying a version or the updater key is reused.

GitHub keeps 10 GB of caches per repository and evicts the least recently used
beyond that. Check the total before adding one (`gh cache list --limit 200`):
once main's entries no longer fit, they evict each other and every job that
relies on them compiles from nothing.

## 2. Versioning and tagging

1. Bump the version in every file the last release commit changed
   (`git show --stat <commit of the last chore(release)>`), refresh the lock files, and rebuild
   the browser transport (`scripts/wasm.sh build`). `packaging/scripts/check-version.sh <version>`
   checks the files whose version reaches a person or the updater; the release workflow runs it
   for the tag before it builds or uploads anything.
2. Add a `CHANGELOG.md` section for the version and update `deploy/.env.example`,
   `deploy/docker-compose.yml` and the Helm `image.tag` default only if the
   default image tag should move.
3. Merge to `main`, then tag the merge commit:

   ```sh
   git tag -a v1.0.0 -m "rein 1.0.0"
   git push origin v1.0.0
   ```

The workflow rejects tags that are not `v<semver>` (pre-release suffixes such as
`-rc.1` are allowed). `REIN_VERSION` for daemon archives comes from the tag, not
from `Cargo.toml`, so the two must still agree for the desktop bundles.

### Pre-release tags

**To rehearse a release, use Run workflow, not a pre-release tag.** No pre-release tag has been
published this way yet, and two steps are expected to fail: the Windows installer (MSI) takes only
numeric pre-release parts, and the package manifests look for the version the bundles were built with.
The phone builds may already have been uploaded to the stores' test tracks by then.

A tag with a semver pre-release suffix (`v1.2.1-rc.1`) is meant as an end-to-end
test of the real pipeline. It builds and signs everything a release does and
publishes a GitHub **pre-release** that is never marked latest, so:

- the relay image gets `:<version>` and `:sha-<commit>` only, never `:latest`;
- no `latest.json` is attached (it is generated and kept as the
  `updater-manifest` workflow artifact instead), and the updater endpoint
  `releases/latest/download/latest.json` keeps serving the last stable release;
- `reind update` keeps resolving the last stable release.

It does attach the desktop bundles, daemon archives, APK/AAB, manifests and a
signed `SHA256SUMS` to the pre-release, and, when their secrets are set,
uploads the AAB to the Play **internal** track and the IPA to TestFlight, as a
release does. Delete the pre-release and its tag afterwards if it should not
stay listed.

## 3. Update signing (Tauri updater)

The updater key is separate from platform code signing. Generate it once on a
trusted machine:

```sh
bun run --cwd apps/desktop tauri signer generate -w ~/.tauri/rein.key
```

This writes a minisign private key and `~/.tauri/rein.key.pub`.

- `TAURI_SIGNING_PRIVATE_KEY` — contents of `~/.tauri/rein.key` (the release
  workflow also accepts the base64 form `tauri signer generate` prints).
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` — its password, if one was set.
- `REIN_UPDATER_PUBKEY` — contents of `~/.tauri/rein.key.pub`.

The two updater secrets are a pair. `REIN_UPDATER_PUBKEY` gives every desktop
and daemon build the key it verifies with, while `TAURI_SIGNING_PRIVATE_KEY`
produces the signature (`SHA256SUMS.sig`, and the desktop `.sig` files). A
release with the public key but without the private key publishes no
`SHA256SUMS.sig`, and every daemon built with that public key then refuses to
self-update. To make that impossible, the release workflow fails when
`REIN_UPDATER_PUBKEY` is set and `TAURI_SIGNING_PRIVATE_KEY` is empty. Set both
or neither.

Back the private key up offline. If it is lost, no installed copy can verify a
future update and users must reinstall manually.

The committed `tauri.conf.json` contains the placeholder
`__REIN_UPDATER_PUBKEY__` so development builds work without secrets. At release
time `packaging/scripts/generate-tauri-config.sh` writes the gitignored
`apps/desktop/src-tauri/tauri.release.conf.json`, which the workflow passes with
`--config`. It sets:

- `plugins.updater.pubkey` from `REIN_UPDATER_PUBKEY`;
- `plugins.updater.endpoints` from `REIN_UPDATER_ENDPOINT` (repository variable),
  defaulting to
  `https://github.com/chark1es/rein/releases/latest/download/latest.json`;
- `bundle.createUpdaterArtifacts: true` when the private key is present, so
  `tauri-action` emits `.sig` files and `latest.json`.

Updater artifacts are omitted when either the private key or the public key is
missing. `includeUpdaterJson` in the workflow follows the private key; the
config script refuses a private key without a public key.

### Self-hosted updates

Point `REIN_UPDATER_ENDPOINT` at any HTTPS URL that serves the
`latest.json` format `tauri-action` produces plus the signed bundles it
references. A plain static file server or object store is enough; there is no
update server to run. Keep the endpoint versioned or swap `latest.json`
atomically. The endpoint is baked into each build, so changing it requires a
release (or the app-specific `plugins.updater.endpoints` override).

### What the app does with it

The desktop shell calls the endpoint 15 seconds after launch and then once an
hour by the wall clock, so a laptop that slept through the hour checks within a
minute of waking (Settings → General → About has a toggle and a **Check for updates**
button). A check that fails (no network yet after login or wake) is tried once
more two minutes later, and it never takes away an update already offered or
downloaded. When `latest.json` names a newer version the app downloads the
signed bundle in the background to `updates/` in its cache folder, verifies it
against `plugins.updater.pubkey`, and shows "rein X.Y.Z is available" with
**Restart to update** and **Later**. The download stays on disk, not in memory,
until you restart. A download that breaks off is tried up to three more times
(after 2, 4 and 8 seconds) and continues from the bytes it has. A verified
download outlives the app: after a relaunch without installing, the next check
that offers the same version verifies the file again instead of fetching it. A
bundle that arrives but can't be used (a bad signature, a full disk) is left
alone by the background checks for 24 hours; **Retry** and **Check for updates**
still fetch it (ADR-261). Restarting reads the file back and verifies it before
anything stops; a file the OS cleared, or one cut short or corrupt, is
downloaded again first, and if that fails nothing is stopped and the download
can be retried. The installer verifies the same bytes again and relaunches.

Before the installer starts, the app stops its daemon, its SSH forwards and
the WSL daemons it supervises, so none of them outlives a Windows install
(where the installer ends the app without its usual exit). If the installer
does not start, they come back. On Windows, opening rein from the Start menu
while the installer is still running leaves the installer alone and exits; the
installer opens the new version when it is done. When the app cannot tell
whether the installer still runs (no installer file of this install, a folder
or file it can't read, or an MSI, which msiexec runs without holding the file
open), it starts no daemon and looks again every two seconds until five
minutes after the install began; only then does it start and say the update
did not apply. Only installer files written since the install began count, so
a locked file from an earlier attempt can't hold rein back.

On Windows the install itself is silent for the NSIS installer
(`rein_<version>_x64-setup.exe`, the per-user default): the app passes `/S
/UPDATE /R`, so no installer window appears and rein starts again by itself.
An MSI install is per-machine and needs an administrator, so it keeps the
`passive` mode (a progress bar and the UAC prompt). The shell picks the mode at
startup from the bundle it was installed with; neither `tauri.conf.json` nor
the release overlay sets `plugins.updater.windows.installMode` (ADR-095).

Another rein (a desktop app or the phone, with the admin scope on that
machine) can update this app from Settings → Hosts: its bundled daemon asks
the app over the control channel the app opened when it started it, the app
downloads the release and installs exactly that download through the same
handoff as **Restart to update** (without its re-check of the feed, so a
release published in between is never installed under the consent given for
the prepared one), and the asking rein sees the machine come back on that
version (ADR-095). A version that did not apply here is not installed again
from elsewhere.

After an update the app runs the daemon it ships with, as T3 Code does with
its backend (ADR-099). Before installing it stops its own `reind` and any other
process running this install's `reind`, and installs only once they are gone.
When it starts, it looks at the daemon that holds the local port: one that
runs this install's `reind` (also under a name `reind update` moved it aside
to, such as `reind.old.exe`) but that this launch did not start, left by a
crash or by an update that could not stop it, is stopped and replaced by a
fresh one. That happens at once when no turn runs, otherwise as soon as the
last turn finishes, or once it has stopped answering for a minute. A daemon from another install
(`reind` on `PATH`, a service) is not this app's to replace: it is left
running, and one at another version is noted in the app's log.

- **No placeholder key in releases.** The committed `__REIN_UPDATER_PUBKEY__` is
  deliberately invalid: a development build fails its check quietly (it is
  logged, never shown). A release must be built through
  `generate-tauri-config.sh` with `REIN_UPDATER_PUBKEY` set, or it ships
  without a working updater.
- **Never commit the private key.** `TAURI_SIGNING_PRIVATE_KEY` is a repository
  secret only; `tauri signer generate -w` writes it outside the repository.
- **Endpoint and workflow agree.** `tauri.conf.json` and the release workflow both
  point at
  `https://github.com/chark1es/rein/releases/latest/download/latest.json`, which
  `tauri-action` uploads when `includeUpdaterJson` is on.
- **Web and mobile** show no notice. Mobile app updates come from the App Store
  and Google Play; the phone's interface also updates over the air from signed
  bundles that a stable tag publishes after the release (the `ota` job), see
  [mobile-ota.md](mobile-ota.md).

### Daemon self-update

`reind update` installs the daemon from the same GitHub release, and uses the
same `REIN_UPDATER_PUBKEY`. The release workflow compiles the key in and bakes in the
release repository (`REIN_REPOSITORY`, defaulting to the workspace
`repository`), so the binary knows where to look without a mock or local
endpoint.

```sh
reind update --check          # print current and latest
reind update                  # install the latest release
reind update --version 1.2.3  # pin a version
reind update --rollback       # restore reind.previous
```

The update downloads the archive for the build's target triple (macOS uses the
universal archive; a release from before the rename, such as
`--version 1.3.0`, only has the `h4rnd-v…` archive, which is used instead) and `SHA256SUMS` with its `SHA256SUMS.sig`, verifies the
signature over the checksum file against the compiled key, and then checks the
archive's SHA-256. The signature is required: a release that only signs the
archive does not bind the version or the target, so it is refused.

A brief GitHub failure does not fail the update (ADR-227). The release lookup
and each download are tried up to three more times, waiting 2, 4 and 8 seconds
(longer when GitHub answers with `Retry-After`, up to a minute), after a 5xx,
429 or 408 answer or a download that broke off. A broken download resumes with
`Range` from the bytes it already has, and a server that can't be reached in
the middle of one (a Wi-Fi drop) counts as brief too. With nothing downloaded
yet, no answer (offline, DNS, refused) is tried once more after 2 seconds. A
connection that stalls for 30 seconds, any other 4xx and a checksum mismatch
fail at once (ADR-261). A connection that keeps sending but at less than 256 KiB a minute
is dropped and resumed on a new connection (up to ten times; after that the
download carries on at whatever pace the link gives). Resumed bytes go through
the same signature and checksum check, so a resume can never install anything
else.

Going back to h4rn 1.3 after 2.0 moved the data folder (`--rollback` from a
2.0 binary that replaced 1.3, or `--version 1.3.0`) keeps the daemon's data:
2.0 leaves `<data>/h4rn` as a link to `<data>/rein` (a symlink, or a directory
junction on Windows), so a 1.3 daemon on its default folder opens the same one.
A 1.3 daemon restarted by rein's service reads that service's settings, and 1.3
only knows the `H4RN_*` names. So the systemd unit and the launch agent
`reind service install` writes set `H4RN_DATA_DIR` and `H4RN_BIND` to the same
values as `REIN_DATA_DIR` and `REIN_BIND`; 2.0 reads the `H4RN_*` names only
while the `REIN_*` ones are unset, so this logs no warning. The macOS launch
agent's folder (`~/.local/share/rein`) and any custom folder therefore reach 1.3
too. The Windows task passes the folder as `--data-dir`, which 1.3 reads as well.
A unit or agent written by an earlier 2.0 build gets the old names on the next
`reind service install`. Its lock file has the same name, so a 1.3 and a 2.0
daemon never run on that folder at once.

Replacement is serialized per installation by a lock file beside the binary. A
second invocation (`update`, `--rollback` or startup recovery) exits with an
explanation instead of racing, and staging files are created exclusively under
unique names. On Unix the new binary is written beside the old one, fsynced, and
renamed over the install path in one step, and `--rollback` is also a single
rename. A crash therefore leaves a runnable binary at the install path.

The rollback copy is never written straight to `reind.previous`: the old binary
is copied into a unique temp file beside it, fsynced, and its size and SHA-256
record is staged the same way. The old `reind.previous.sha256` is then removed
and the backup is renamed into place; that rename is the single commit point
for the backup. The new sidecar is published afterwards as an optional extra
check. A crash or failure before the backup rename leaves the previous pair (or
the previous backup alone) untouched, and a crash or failure after it leaves a
backup without a sidecar, which `--rollback` still accepts after its size and
executable checks. There is no window in which the new backup sits next to the
old backup's checksum, so the last good release always stays rollbackable.
`--rollback` refuses a backup that is missing, empty, not executable (on Unix)
or, when its record is present, does not match it, so a copy interrupted by a
crash or power loss can never replace the installed binary. On Windows a
running executable cannot be replaced in place. The update keeps that
copy at `reind.previous.exe`, renames the running `reind.exe` to
`reind.old.exe`, and moves the new binary in; if that is interrupted, the next
start restores `reind.old.exe` (or `reind.previous.exe`) before doing anything
else. Recovery derives the install path from the moved-aside name, so it works
even though `reind.exe` is missing, and it publishes a copy taken from
`reind.previous.exe` with a temp file and rename rather than a plain copy. It
runs the same checks as `--rollback` on that copy first: an empty,
non-executable or truncated `.previous` is left in place with an explanation
instead of being published. The scheduled task installed by
`reind service install` uses an inline launcher that waits up to 30 seconds for
the installation lock, then repairs a missing `reind.exe` itself (from `.old`, a
moved-aside `.failed`, or `.previous` through a staging file and rename, after
checking that copy is non-empty and matches its recorded checksum) before
starting the daemon. Because the launcher does that work rather than calling
`--recover-only`, it also starts correctly when the binary at the install path is
an older image that predates that flag. Before a Windows update or rollback
renames anything, `reind` rewrites the registered task's launcher with this
version (the install script's `-NoStart` mode), so a legacy task that launched
`reind.exe` directly becomes recoverable too; a task that runs a different
installation is left alone. If the registered task exists but its action cannot
be read (PowerShell is missing, the query fails or returns a non-zero status,
or the output cannot be parsed), the update refuses before any rename instead of
assuming there is nothing to prepare; `--force` overrides that and prints the
manual recovery steps. An older task that passed no `--data-dir` is migrated
with the daemon's default data directory, which is what it was already using.
Migrating a legacy task stops it, so the update probes the daemon for active
turns once more immediately before the migration; only when that migration
actually ran and the replace then fails does it start the service again (or
tell you to run `reind service restart` after printing why). A refusal before
the migration, or a task that belongs to another installation, leaves the
running daemon alone. The update releases the installation lock
before it triggers the restart, so the launcher never has to wait for the process
that started it. Tasks registered by older releases under the machine-wide
`rein` name are removed by the next install or uninstall. Without a service, run
the moved-aside binary (for example `reind.old.exe --version`) and it repairs the
install path.

The update restarts the service only when the registered unit, plist or task
runs the binary that was replaced. If it launches a different installation, the
update says which path that is and leaves it alone; if the restart fails, the
binary is still installed and the command warns with `reind service restart` as
the next step. On Windows the restart's stop step (`schtasks /End`, or
`Stop-ScheduledTask`) is best-effort because it fails when the task is not
running; only the start step must succeed.

`reind service install` follows the launchd rule on Linux: when it wrote a
changed unit and the unit is active, it runs `systemctl --user enable` and then
`systemctl --user restart` after `daemon-reload`, so the new `ExecStart=` and
environment take effect now and an active-but-disabled unit still comes back at
login; when the unit was unchanged or is stopped, it runs `enable --now` as
before. An unchanged active unit is not bounced.

A running daemon that reports an active turn stops the update with an
explanation unless `--force` is passed. The guard probes the daemon the
registered unit, plist or task actually starts. It resolves that service's
endpoint in the daemon's own order: a `--bind` argument in the registered
command line, then `REIN_BIND` from the service's environment (systemd
`Environment=` and `EnvironmentFile=` plus the user manager environment, launchd
`EnvironmentVariables`, or the account-wide Windows environment), then the
compiled default. reind has no config file, so there is no config-file step. A
source the service may use that cannot be read (the systemd user manager
environment, an `EnvironmentFile` the manager names, or the account-wide Windows
environment) leaves the target unverified, so the update refuses unless
`--force` is passed. On Linux the command line comes from `systemctl --user show
-p ExecStart --value`, and the environment from `systemctl --user show -p
Environment -p EnvironmentFiles --value`, which both include runtime drop-ins;
the unit files (with reset-and-override drop-ins and `%h`) are read only when
systemctl cannot answer. The updater's own `--bind` is
never used, so an idle daemon elsewhere on the machine cannot make a busy service
look safe. If the registered service's executable or endpoint cannot be read,
the update refuses unless `--force` is passed. The guard fails closed and is
checked again immediately before the binary is replaced: a daemon that is
running but does not answer its health check, or one whose health response
omits `active_turns`, also blocks the update unless `--force` is passed. When the daemon
reports `restart_idle`, a busy answer blocks the update even with no active turn.
`--rollback` uses the same guard. If a turn starts after the new binary is
installed but before the restart, the update keeps the installed binary, skips
the restart, and tells you to restart reind when the turn finishes with
`reind service restart`, so the turn is never cut off; a rollback says the same
with "binary restored". A build with no
`REIN_UPDATER_PUBKEY` refuses to replace the binary and prints the manual
download, verify and restart steps instead. A release needs the signed
`SHA256SUMS` for its daemon to update itself.

Release metadata requests have a short total timeout (20 s). Asset downloads do
not: a large archive may legitimately take minutes, so they are bounded by a
30 s idle/read timeout and give up only when the transfer stops making progress.

#### From another rein (ADR-095)

A standalone daemon can also be updated from another rein's hosts list, when
its service started it and starts it again after a failure exit: the systemd
unit with `Restart=on-failure` (the shipped one), the launch agent with
`KeepAlive { SuccessfulExit = false }` (the shipped one), or the Windows task
written by this release's `reind service install`, whose launcher runs the
daemon again when it exits with code 75. On Linux the effective policy counts,
drop-ins included: a `RestartPreventExitStatus=` or `SuccessExitStatus=` that
lists 75 turns it off. It downloads and verifies the release exactly like
`reind update`, keeps it for five minutes, and on the commit asks the service
again whether it still restarts the daemon (refusing without touching
anything if not), takes the same lock, then replaces its binary, writes
`host-update.json` in the data directory, and exits with 75 so the service
starts the new binary. A task from
an older release reports that its service must be reinstalled, a daemon started
by hand says to update it on that machine, and a build without
`REIN_UPDATER_PUBKEY` never offers it. A release that started on the old
version again is not installed from elsewhere a second time; run `reind update`
on that machine.

Turns running on that machine no longer have to be stopped first when it
continues threads after restarts (ADR-117, on by default): the update pauses
them, and the restarted daemon continues each one whose agent can resume its
conversation. The others wait for **Continue**. With the setting off, the commit
still refuses with `active_turns` until the person agrees to stop them.

#### Which release another rein offers (ADR-138)

Every daemon says in its `hello` which release its own update would install
(`SelfUpdate.available_version`), and other reins hold it to the newest of that
and their own idea of the newest release. So a phone or the web, which have no
updater, still offer **Update** for a machine behind the newest release, even
when the phone's own build is older. A standalone daemon reads the release feed
for it once 30 s after it starts and then at most every six hours, only when a
client connects (30 minutes after a failed read); a preparation's read refreshes
it too. The bundled daemon of a desktop app reports what the app's own four-hour
check found, sent by the app over the control channel. An older daemon or app
reports nothing, and clients fall back to their own target.

A standalone daemon offers only a release it can install: one that lists this
target's archive, `SHA256SUMS` and `SHA256SUMS.sig`. While a release's assets
are still uploading, no machine offers it yet. When what a daemon offers
changes after a client connected, it says so on the open connection
(`host_update_available` on the `hosts` topic), so a phone already connected
sees the new release without reconnecting.

## 4. Repository secrets and variables

Set these under **Settings → Secrets and variables → Actions**. Names are used
verbatim by the workflow. The platform signing secrets belong in the `release`
**environment** (Settings → Environments), not in repository secrets: the
desktop, Android and iOS jobs take that environment only on a pushed tag, so a
pull request's dry run never sees them. Limit the environment's deployment
rule to `v*` tags. The updater keys stay repository secrets, because the
prepare, daemon and publish jobs read them too.

### Required for every release

| Name | Kind | Purpose |
|---|---|---|
| `GITHUB_TOKEN` | automatic | Draft release, asset upload, GHCR push. No setup. |
| `REIN_UPDATER_PUBKEY` | secret | Minisign public key for the desktop and daemon updaters. Requires `TAURI_SIGNING_PRIVATE_KEY`; the workflow refuses a release with the public key alone. The workflow falls back to the pre-rename secret `H4RN_UPDATER_PUBKEY` (secret values cannot be copied), so existing repositories need no change. It must stay the key h4rn 1.x was built with, or 1.x apps and daemons cannot update. |

### Optional, per platform

Leave a group unset to skip signing/upload for that platform. CI still builds
unsigned desktop bundles and compiles the iOS simulator app.

| Name | Platform | Purpose |
|---|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | updater | Minisign private key. Required whenever `REIN_UPDATER_PUBKEY` is set; enables `.sig`, `SHA256SUMS.sig` and `latest.json`. |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | updater | Password for the private key. |
| `REIN_UPDATER_ENDPOINT` | updater | **Repository variable**, not a secret. Update manifest URL. `H4RN_UPDATER_ENDPOINT` is read when it is unset. |
| `WINDOWS_CERTIFICATE_BASE64` | Windows | Base64 of an Authenticode `.pfx`. |
| `WINDOWS_CERTIFICATE_PASSWORD` | Windows | `.pfx` password. |
| `MACOS_CERTIFICATE` | macOS | Base64 of the **Developer ID Application** `.p12` (certificate and private key). |
| `MACOS_CERTIFICATE_PASSWORD` | macOS | That `.p12`'s password. |
| `MACOS_SIGNING_IDENTITY` | macOS | `Developer ID Application: <name> (<team id>)`. |
| `IOS_CERTIFICATE` | iOS | Base64 of the **Apple Distribution** `.p12`. |
| `IOS_CERTIFICATE_PASSWORD` | iOS | That `.p12`'s password. |
| `IOS_APP_PROFILE` | iOS | Base64 of the **App Store** provisioning profile for `dev.spwnd.rein` (`rein App Store`, valid until 2027-09-29). |
| `IOS_NSE_PROFILE` | iOS | Base64 of the **App Store** provisioning profile for `dev.spwnd.rein.notifications` (`rein notifications App Store`, valid until 2027-09-29). |
| `APPLE_TEAM_ID` | macOS/iOS | Apple team id. |
| `APPLE_API_KEY` | App Store Connect | `.p8` contents of a Team key with the App Manager role. Notarises the Mac app, provisions the iOS app and uploads to TestFlight. |
| `APPLE_API_KEY_ID` | App Store Connect | Key id; CI writes the key as `AuthKey_<id>.p8`. |
| `APPLE_API_ISSUER` | App Store Connect | Issuer UUID. |
| `APPLE_ID` | macOS/iOS | Fallback to the API key: Apple account for notarisation and TestFlight upload. |
| `APPLE_PASSWORD` | macOS/iOS | App-specific password for that account. |
| `ANDROID_GOOGLE_SERVICES_JSON` | Android | The Firebase `google-services.json` for the phone app's id. Without it the release build cannot receive alerts. |
| `ANDROID_KEYSTORE_BASE64` | Android | Base64 of the upload keystore. |
| `ANDROID_KEYSTORE_PASSWORD` | Android | Keystore password. |
| `ANDROID_KEY_ALIAS` | Android | Upload key alias. |
| `ANDROID_KEY_PASSWORD` | Android | Key password. |
| `PLAY_STORE_JSON_KEY` | Android | Play service-account JSON for the upload. The Google Cloud project that owns it must have the Google Play Android Developer API enabled. |

Where the store builds go is set by **repository variables** (Settings → Secrets and
variables → Actions → Variables), not secrets:

| Variable | Default | Purpose |
|---|---|---|
| `REIN_PLAY_TRACK` | `internal` | Play track the AAB goes to. `alpha` is Play's default closed track; a custom closed track goes by its name as shown in Play Console (rein uses `Alpha Track`). A `completed` release on a reviewed track is sent for review when the upload commits (unless managed publishing is on in Play Console). |
| `REIN_PLAY_RELEASE_STATUS` | `completed` | Must be `draft` while the app has never been rolled out on any track; Play refuses anything else then. |
| `REIN_TESTFLIGHT_GROUPS` | unset | Comma-separated TestFlight beta groups. |
| `REIN_TESTFLIGHT_EXTERNAL` | unset | `true` adds the processed build to those (external) groups and submits it to Beta App Review. Otherwise it only gets its notes, for internal testers. |
| `REIN_IOS_USES_NON_EXEMPT_ENCRYPTION` | unset | The build's export-compliance answer (`true`/`false`). Unset leaves the question open in App Store Connect, and an external build cannot be submitted until it is answered. rein uses `false`: its Noise and TLS encryption is standard algorithms only, which needs no documentation outside France (App Store Connect refuses a declaration for that case). Before the App Store lists the app in France, upload a French encryption declaration. |

The "What to Test" text links to the GitHub release. Beta App Review also needs the
app's test information (description, feedback email, review contact and sign-in
details) filled in once in App Store Connect.

`scripts/mobile-android.sh build-release` reads `ANDROID_KEYSTORE_PATH` (not
`..._BASE64`), so local builds export the decoded file path. CI decodes the
base64 secret into `$RUNNER_TEMP` first.

### Updating the updater public key

`REIN_UPDATER_PUBKEY` is read as a secret because the workflow interpolates it
directly into the release config. If you prefer a variable, change the workflow
reference in the same commit; do not set both.

## 5. Platform signing details

### Windows

`packaging/windows/sign.ps1` is wired through
`REIN_WINDOWS_SIGN_COMMAND`, which the workflow puts into `tauri.release.conf.json`
as `bundle.windows.signCommand`. It signs MSI and NSIS artifacts with `signtool`
and a timestamp, and exits successfully without a certificate so PR and local
builds stay unsigned. `WINDOWS_TIMESTAMP_URL` overrides the timestamp server.

### macOS

Each architecture's bundle is signed with the Developer ID certificate and
notarised in its own job. The workflow exports the `MACOS_*` secrets under the
`APPLE_CERTIFICATE*`/`APPLE_SIGNING_IDENTITY` names `tauri-action` reads, writes
the API key to `AuthKey_<id>.p8` and sets `APPLE_API_KEY` (the key id),
`APPLE_API_ISSUER` and `APPLE_API_KEY_PATH`, which is what Tauri notarises
with. A job with a certificate but no notarisation credentials fails, because
Gatekeeper refuses a signed but unnotarised app just like an unsigned one.
Without a certificate the DMGs are unsigned, the release run warns, and a
downloaded app opens only after
`xattr -dr com.apple.quarantine /Applications/rein.app`.

### Android

`apps/mobile/native/android/app/build.gradle.kts` overlays the generated project
(see `REIN_ANDROID_CONFIG` in `scripts/mobile-android.sh`). It reads
`ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and
`ANDROID_KEY_PASSWORD`; when the keystore path is absent it falls back to the
debug key so `build-release` still produces an installable artifact. The
`versionCode` is the GitHub run number, supplied by a temporary config overlay.

The Play upload runs `packaging/fastlane/android` lane `internal` after the
artifact is collected. It is skipped when `PLAY_STORE_JSON_KEY` is empty.

### iOS

`packaging/fastlane/ios` lane `beta` uploads `REIN_IPA_PATH` to TestFlight, and
lane `distribute` waits for Apple to process it, then sets its notes and
testers. Both are skipped unless `IOS_CERTIFICATE`, `IOS_CERTIFICATE_PASSWORD`, `APPLE_TEAM_ID`,
`IOS_APP_PROFILE`, `IOS_NSE_PROFILE` and the three `APPLE_API_*` secrets all
exist. The release build signs manually: the job imports the Apple Distribution
certificate into a keychain of its own, installs both App Store profiles and
writes `ExportOptions.plist` naming the profile for each bundle, and
`REIN_IOS_SIGNING_STYLE=Manual` switches the release configuration of the app
and the extension to manual signing. Two easier routes do not work. Tauri's own
`IOS_CERTIFICATE` path writes a profile map with only the app in it, so the
extension shipped without a profile (App Store Connect error 90174). Xcode's
automatic export needs cloud signing, which App Store Connect refuses an API key
without the Admin role. "Collect the IPA" fails if any bundle in the IPA lacks
`embedded.mobileprovision`. When the profiles expire, or the certificate is
replaced, create new App Store profiles for both App IDs (in Certificates,
Identifiers & Profiles or through the API) and replace the two secrets. The App
IDs `dev.spwnd.rein` and `dev.spwnd.rein.notifications` and the App Store
Connect app record must exist first. Unsigned runs build the simulator target
instead of the signed archive; both compile `apps/mobile/native/ios` (the Swift Keychain
plugin) through `apps/mobile/src-tauri/build.rs`. After `tauri ios init` it runs
`scripts/mobile-ios-notifications.sh`, which adds the Notification Service
Extension (`dev.spwnd.rein.notifications`) that words alerts in the phone's
language; `APPLE_TEAM_ID` becomes the extension's signing team. A signed build
needs an App ID and a provisioning profile for the extension as well as for the
app (see [mobile-notifications.md](mobile-notifications.md#the-notification-service-extension)).

## 6. Relay image and chart

`connect-image` builds `deploy/Dockerfile` once per architecture on a native
runner (`linux/amd64` on `ubuntu-24.04`, `linux/arm64` on `ubuntu-24.04-arm`)
and pushes each image by digest; `connect-image-merge` then logs in to GHCR with
`GITHUB_TOKEN` and creates the multi-arch manifest with the version, `latest`
and `sha-<commit>` tags (`latest` is skipped for a pre-release). The jobs need
`packages: write` (already set) and the package must allow the repository to
publish it on first push.

`deploy/docker-compose.yml` is pinned to
`ghcr.io/chark1es/rein-connect:<version>`; a local build adds
`deploy/docker-compose.build.yml`:

```sh
docker compose -f deploy/docker-compose.yml \
               -f deploy/docker-compose.build.yml up -d --build
```

The Helm chart lives at `packaging/helm/rein-connect` and is versioned with the
application. It is not pushed to a chart repository by CI; install it from a
checkout:

```sh
helm install rein packaging/helm/rein-connect \
  --namespace rein --create-namespace \
  --set config.publicBaseUrl=https://connect.example.com \
  --set config.allowInsecure=false \
  --set ingress.enabled=true --set ingress.hosts[0].host=connect.example.com
```

See `packaging/helm/rein-connect/values.yaml` for Postgres-in-chart versus
`externalDatabase.url`, chart-managed versus `secrets.existingSecret`, and the
required `database-url`, `kek` and `signing-key` keys. The chart reuses generated
secrets across upgrades via `lookup`; back up the Secret alongside Postgres.

## 7. Package-manager manifests

`packaging/scripts/update-manifests.sh` fills the checked-in templates from the
release artifacts and writes `packaging-out/`:

- `winget/manifests/r/Rein/rein/<version>/` — three-file manifest for a
  `microsoft/winget-pkgs` PR. It points at the MSI URL and hash. The package
  was `H4rn.h4rn` up to 1.3; `Rein.rein` is a new identifier, so
  `winget upgrade` does not move an `H4rn.h4rn` install to it. The rein MSI
  keeps h4rn's upgrade code, so installing `Rein.rein` (or updating in the app)
  replaces the h4rn install in place; `winget uninstall H4rn.h4rn` afterwards
  only drops winget's stale entry if one remains.
- `homebrew/rein.rb` — cask for a tap or `homebrew-cask` PR. It uses `arch`
  to pick `rein_<version>_aarch64.dmg` or `rein_<version>_x64.dmg`, with a
  hash for each. It `conflicts_with cask: "h4rn"`: Homebrew does not move a
  cask to a new token, so an h4rn user runs `brew uninstall --cask h4rn` (not
  `--zap`, which would delete the data rein carries over) and then
  `brew install --cask rein`. The cask's caveats say so.
- `aur/PKGBUILD` and `.SRCINFO` — `rein-bin`, which repackages the x86_64
  `.deb` (desktop app plus bundled `reind`). x86_64 only.

CI uploads the rendered directory and `packaging-manifests.tar.gz`. It never
pushes to winget, Homebrew or AUR. To publish, copy the rendered files into a
fork/branch and open the PR (or `git push` the AUR repo).

## 8. Local verification

These reproduce CI steps without publishing anything:

```sh
# Formatting, lints and tests (required before a release PR). CI runs the
# suite with cargo-nextest (same tests), then `cargo test --doc`.
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Standalone daemon release binary + archive
cargo build --release -p rein-daemon
packaging/scripts/build-daemon-archives.sh x86_64-unknown-linux-gnu dist/daemon

# Android release AAB/APK (needs JDK 21, Android SDK/NDK, Rust Android targets)
export JAVA_HOME="$HOME/.local/jdk/jdk-21.0.13+9"
scripts/mobile-android.sh build-release

# Android JVM unit tests, as CI's mobile-android job runs them after its build
scripts/mobile-android.sh build && scripts/mobile-android.sh test

# Relay image, single platform (Docker Desktop's docker.exe works from WSL)
docker.exe buildx build --platform linux/amd64 -f deploy/Dockerfile -t rein/connect:dev .

# Chart and workflow syntax
helm lint packaging/helm/rein-connect
helm template rein packaging/helm/rein-connect \
  --set secrets.kek="$(openssl rand -base64 32)" \
  --set secrets.signingKey="$(openssl rand -base64 32)" \
  --set postgres.auth.password=test >/dev/null
actionlint
bash -n packaging/scripts/*.sh scripts/mobile-android.sh
# Manifests and latest.json from per-architecture asset names
packaging/scripts/test-release-scripts.sh

# Compose rendering (requires the mandatory env values)
docker compose -f deploy/docker-compose.yml config >/dev/null
```

Windows bundles are built from WSL with `scripts/desktop-build-windows.sh build`;
`all` additionally launches the app, checks the sidecar on `127.0.0.1:47800`,
screenshots it and confirms the sidecar exits. macOS bundles require a Mac, and
iOS requires macOS plus Xcode.

## 8a. Suites that run only through scripts

CI runs the Postgres-only `#[ignore]`d suites (`rein-connect` `postgres` and
`skills`) and `rein-daemon`'s `relay_ci` in the `rust-test-integration` job
against a `postgres:16` service (`scripts/ci-postgres-tests.sh`). No other
daemon test needs Postgres alone. These suites need a real OrbitID, which CI
does not have, so they run only through scripts before a release:

| Suite | Command |
|---|---|
| `rein-connect` `orbitid` (OIDC, device grant, issuer checks) | `./scripts/test-connect.sh --orbitid` |
| `rein-daemon` `remote` (device-grant sign-in, pairing, relay) | `./scripts/test-remote.sh` |

Both need Docker and an OrbitID image (`REIN_ORBITID_SOURCE`, default `$HOME/.t3/projects/orbitid`).

## 9. Release checklist

1. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`
   and `cargo test --workspace` pass.
2. Versions agree everywhere listed in §2; `CHANGELOG.md` has the section.
3. `actionlint` and `helm lint` pass locally, or the PR's `packaging` CI job is
   green. If the release PR changed the release workflow or `packaging/`, its
   **Release** dry run is green too.
4. Required secrets from §4 are present; the updater key is backed up.
5. For the fastest run after a dependency change, wait for the **Release cache**
   run on the merge commit.
   Push the tag. Watch the draft release until every matrix job is green.
   (A `v<version>-rc.N` tag first is a full rehearsal that moves no `latest`;
   see §2.)
6. Download `SHA256SUMS` and one artifact per platform; verify with
   `sha256sum -c` / `shasum -a 256 -c`, and verify `SHA256SUMS.sig` when the
   updater key is configured.
7. Confirm the relay image manifest lists both architectures:
   `docker buildx imagetools inspect ghcr.io/<owner>/rein-connect:<version>`.
8. Confirm `latest.json` points at this version if the updater is enabled, lists
   `darwin-aarch64`, `darwin-x86_64`, `windows-x86_64` and `linux-x86_64`, and
   that a previous install (including a universal macOS install) offers the
   update.
9. Submit the generated winget, Homebrew and AUR manifests from
   `packaging-out/` (or the release asset) as separate PRs.

## 10. Failure and rollback

- A failed job leaves the GitHub release as a draft. Fix, delete the tag locally
  and remotely, and re-tag the corrected commit; never edit assets into a
  published release by hand.
- To withdraw a bad release, mark it pre-release or delete the release and move
  the `latest` image tag back to the previous version. Desktop installs keep the
  version they have until they see a newer `latest.json`.
- Rotating the updater key invalidates update checks for existing installs.
  Ship one release signed with the old key that points users at a manual
  download, or keep the old key available for verification.
