# Phone interface updates (over the air)

The Android and iOS apps can update their **interface** without a new store
build, the way Expo apps get updates. The phone downloads a signed build of the
web interface (`apps/ui/dist`) in the background and runs it from the next
time the app starts. Decision record: [ADR-120](decisions.md#adr-120-the-phone-updates-its-interface-over-the-air-from-signed-bundles).

The desktop app has its own full updater ([release.md §3](release.md#3-update-signing-tauri-updater)),
and the hosted web app updates when the relay serves a new build, so neither
uses this.

## What can and cannot ship this way

| Ships over the air | Needs a store build |
| --- | --- |
| Anything in `apps/ui`: screens, copy, translations, styles, client logic, protocol handling the daemon already supports | Rust in `apps/mobile/src-tauri` (commands, the OTA code itself) |
| | Tauri plugins and their versions (`apps/mobile/package.json`, `Cargo.lock`) |
| | `apps/mobile/native/**`: the Android overlay, Swift packages, the notification extension |
| | Capabilities, `tauri.conf.json`, `Info.plist`, permissions, icons |

An interface update must keep calling only the native commands the installed
build has. The fingerprint below enforces that.

## The fingerprint (Expo's runtimeVersion)

`scripts/ota-fingerprint.mjs` prints a SHA-256 over everything native the
interface talks to:

- every tracked file under `apps/mobile/src-tauri` except `icons/`;
- every tracked file under `apps/mobile/native`;
- `apps/mobile/package.json`;
- `scripts/mobile-android.sh` and `scripts/mobile-ios-notifications.sh`, which
  shape the generated native projects;
- native code the phone compiles from outside its folder: the preview forward's
  IPC (`apps/desktop/src-tauri/src/port_forward.rs`, a `#[path]` module) and
  `crates/rein-port-forward` (a path dependency), ADR-158.
  `node scripts/ota-fingerprint.mjs --self-test` runs in CI and fails when a
  `#[path]` module or path dependency of the phone crate is not listed.

Only tracked files count, so `gen/`, `target/` and other generated files never
do. The app version in `tauri.conf.json`, `Cargo.toml`, `Cargo.lock` and
`package.json`, the Android Gradle `versionName` fallback and the matching
`rein-port-forward` package version are left out. Bumping them alone keeps
phones on the same runtime. Changes to SDK levels, dependencies and other
native settings still change the fingerprint.

The release jobs compile the fingerprint into the store builds
(`REIN_OTA_RUNTIME`), with the built-in bundle's id (`REIN_OTA_EMBEDDED_ID`) and
the updater public key (`REIN_UPDATER_PUBKEY`). **A build without all three
never checks and always runs its built-in interface**: local, emulator and dry
run builds are like that. A phone only takes a bundle whose fingerprint equals
its own. Changing any native file gives a new fingerprint, so phones on older
store builds keep their interface until they install the new build.

CI checks that the script runs and gives the same value twice.

## Where bundles live

Each fingerprint has one rolling GitHub pre-release, tagged `ota-` plus the
fingerprint's first 16 hex digits (64 bits). It holds three files, replaced on
every publish:

- `bundle.tar.gz`: the interface, packed reproducibly;
- `manifest.json`: schema, `id`, `createdAt`, `fingerprint`, `uiVersion`,
  `archiveSha256`, `archiveSize`, `commit` and optional `notes`;
- `manifest.json.sig`: a minisign signature over the exact manifest bytes,
  made with the same key that signs the desktop updater and `SHA256SUMS`.

The phone reads
`https://github.com/chark1es/rein/releases/download/ota-<fp16>/manifest.json`.
The base URL is one constant in `apps/mobile/src-tauri/src/ota/runtime.rs`; a
test build can override it with `REIN_OTA_BASE_URL`.

A bundle's `id` is `<createdAt>-<commit first 12>`, where `createdAt` is the
source commit's time. Bundles order by it. A bundle built from the same commit
as a store build has the same id as that build's interface, so the phone does
not download its own interface again.

These releases are never drafts and never `latest`, and the publish script
checks that after every upload. The desktop updater endpoint
(`releases/latest/download/latest.json`), `reind update`
(`releases/latest`, or `releases/tags/v<version>`) and the website's download
links all follow the latest release or a `v` tag, which GitHub never resolves
to a pre-release, so none of them can pick an `ota-*` release.

## What the phone does

1. **Check.** At launch and when the app comes back to the foreground, at most
   once an hour, and whenever **Settings → About → Check for updates** is
   tapped. The work runs on a background thread.
2. **Verify.** The signature is checked over the manifest bytes before any
   field is read, then the fingerprint, then that the bundle is newer than the
   built-in, active and staged ones and has not been blocked. The archive is
   capped at 50 MB and hashed while it streams; a wrong size or SHA-256 stops it.
3. **Unpack.** Only plain files and folders with relative paths are allowed;
   absolute paths, `..`, symlinks, hard links and device entries refuse the
   whole bundle. It is unpacked into a scratch folder, must have `index.html`
   and no inline `<script>` (it would need a CSP hash only the built-in bundle
   gets; inline styles are fine under `style-src 'unsafe-inline'`), and is then
   renamed into `ota/bundles/<id>` in app data. The publish script applies the
   same rule first (`packaging/scripts/ota-html-check.mjs`).
4. **Stage.** The bundle becomes `pending`, and the app shows one toast, "An
   update is ready", with **Restart**. It is not shown again for that update.
5. **Apply.** The next cold start runs it. **Restart** runs it at once: the
   shell switches the folder it serves and reloads the page. The app also
   switches on its own when the person comes back after it was away for at
   least five minutes, unless an upload is under way, a text field with
   something typed in it has the focus, the app was left for the sign-in
   browser or a file picker, or the return came with a link or a notification
   tap (`lib/platform/otaSafeApply.ts`). It waits a second after the return, so
   a link delivered just after the page shows, a touch or a key cancels it.
   Drafts are written first, and saved threads draw at once after the reload.
6. **Confirm.** A new bundle is on probation until the app shell has rendered,
   the core thread view chunk has evaluated, and then five seconds have passed
   without any error boundary catching a render error (`ota_mark_healthy`,
   called by `phoneOtaReady` in `App.tsx`; ADR-222). A bundle that draws its
   first screen and then fails as data arrives stays on probation, so the next
   start rolls it back.

The app serves files through its own asset provider (`ota/assets.rs`), so a
downloaded interface has the same origin, IPC, capabilities and
Content-Security-Policy as the built-in one. If anything about the downloaded
bundle is unusable, the built-in interface is served.

State is a small JSON file (`ota/state.json` in app data) holding the active,
previous and pending bundles, whether this start served the active one's page,
the bundle with one strike, and the blocked ids. It is replaced atomically.

## Rollback

- If the app starts while the active bundle is still on probation and the last
  start served its page (`index.html`), that start crashed, hung or was ended
  before the interface was confirmed. It counts against the bundle only if that
  start died in the foreground, or had been in the foreground for at least
  10 s in all (the shell adds it up from `Suspended`/`Resumed`): long enough
  for a good bundle to confirm. The first time, the phone goes back to
  the previous confirmed bundle, or to the built-in one, for now, and stages
  the bundle again: after ten minutes the next start (or a safe return to the
  app) tries it once more, and **Restart** tries it at once. A second such
  start **blocks it for good**. About says "An update didn't start, so the
  previous interface is back." One strike is not enough because plenty that is
  not the bundle's fault ends a start early: iOS or Android reclaiming memory,
  or the app swiped away during a slow start.
- A start that ended before the page was served never ran the bundle, so it is
  no strike: the bundle stays on probation. Nor is a start that was looked at
  for a few seconds, left, and ended later in the background (iOS ends
  suspended apps for memory, often hours later).
- If the active bundle's folder is missing (an interrupted move, a restore, app
  files cleared), the phone goes back the same way but does not block it, so
  the same update can be downloaded again.
- A store update changes the fingerprint: everything downloaded for the old
  one is dropped.
- A built-in interface at least as new as a downloaded one wins.
- At most the active, previous and pending bundles are kept on disk.

Confirming takes the first several seconds of a start (the thread view, then
5 s quiet). A start closed from the app switcher before that is no strike
unless it had been in front for 10 s or more, which only a start that was
slow to confirm reaches. Two such starts count as two failed starts and block
the bundle; the next publish (a newer id) is taken again.

## Publishing

- **Automatically on main.** A push changing `apps/ui`, `bun.lock`, the root
  `package.json` or `patches/` calls [Phone interface update](../.github/workflows/ota.yml)
  after CI's **Check** passes. It runs on the exact commit that passed.
- **On demand.** In Actions, run **Phone interface update** on `main` with
  optional notes. This skips the changed-path check. Both main paths skip
  pre-release app versions and wait for a matching stable native runtime.
  The job summary explains when a new store build is needed. If a compatible
  store build was still running when the check skipped an update, run the
  workflow on main again after the stable release is published.
- **With a stable release.** The [release workflow](../.github/workflows/release.yml)
  publishes the tag's interface after the GitHub release succeeds. Pre-release
  tags build the apps for testing and never update the rolling bundle.

Each OTA-enabled stable release includes `mobile-runtime.txt` in its checksums.
[The release planner](../packaging/scripts/mobile-release.sh) reads the latest
stable release's recorded fingerprint. A missing record (including the first
release with this change) or a different fingerprint requires fresh Android and
iOS builds. A match skips both builds and store uploads, carries the previous
APK and AAB forward after checking their checksums, and delivers the interface
over the air. To force new store builds, set the repository Actions variable
`FORCE_MOBILE_BUILD` to the exact upcoming tag, including the `v`, before
pushing it. Use this for app icon changes, which are excluded from the
fingerprint. The value `true` forces every stable tag until cleared.

All publishers use `packaging/scripts/ota-publish.sh` and the phone's
`bun run --cwd apps/ui build`. They queue per runtime. An older CI run or
tag cannot replace a newer bundle. If an upload is interrupted, rerun that
publish or publish a newer commit for the same runtime.

The updater key pair belongs in **repository** secrets, as for desktop and
daemon updates (see [release setup](release.md#4-repository-secrets-and-variables)).
The signing step reads `TAURI_SIGNING_PRIVATE_KEY` and its optional password.
The script verifies the signed manifest against `REIN_UPDATER_PUBKEY`
(falling back to `H4RN_UPDATER_PUBKEY`) before upload. Keep the `release`
environment restricted to `v*` tags. Main needs no store credentials.

**Testing the script.** `packaging/scripts/test-ota-publish.sh` makes a
throwaway key, publishes a small bundle into a temp folder and verifies it with
the phone's own verifier (`a_published_fixture_verifies`). It also checks that
the publish verifier refuses another key and a changed manifest, and that a
mismatched `REIN_UPDATER_PUBKEY` stops the publish. CI runs it in the Tauri
crate job after building the interface, with `REIN_OTA_REAL_DIST=apps/ui/dist`,
so the real interface is packed, size-capped, signed and verified on every
change. The script needs GNU tar and `sha256sum`, so run it on Linux (or in a
Linux container on a Mac).

## Store policy

Both stores allow this, within limits:

- **Apple** (App Review Guideline 3.3.2 and the Developer Program License):
  an app may download interpreted code such as JavaScript run by WebKit, as
  long as it does not change the app's primary purpose, create a storefront for
  other code, or bypass signing, sandbox or OS features.
- **Google Play** (Device and Network Abuse policy): an app may not update
  itself outside Play with executable native code (dex, JAR, .so), but code
  run in a WebView is exempt.

rein's interface updates are JavaScript, HTML and CSS for the same app,
running in the same WebView sandbox, with no new native code and no new
permissions. Anything that changes what the app is for, or needs a new
permission, ships through the stores.

## Needs a device test

Interface updates have not been tried on a phone yet:

1. Install a store build (TestFlight or Play internal) made from a `v*` tag.
2. Run **Phone interface update** from `main` with a visible interface change.
3. Open the app: the toast appears; About shows "An update is downloaded".
4. Close and reopen: the change is there; About shows "Update <commit> (<date>)".
5. Publish a deliberately broken bundle (for example one whose script throws
   before React mounts), relaunch twice, and check the app is back on the
   previous interface and About says so.
