# Mobile

rein ships one Tauri v2 shell for Android and iOS. The shell is deliberately thin: it loads the
same React bundle as the desktop app, and every product behaviour still goes through the daemon's
WebSocket protocol (ADR-001). What the native side adds is the small set of things a WebView
cannot do on its own:

| Concern | Implementation |
|---|---|
| Pairing secret | Android Keystore (AES-256/GCM) behind `secret_get` / `secret_set` / `secret_delete` (ADR-016) |
| QR pairing | `tauri-plugin-barcode-scanner` (ML Kit on Android, Vision on iOS) |
| `rein://` links | `tauri-plugin-deep-link`, generated intent filter / `CFBundleURLTypes` from `tauri.conf.json` |
| Android back button | `MainActivity` asks the page to go back, and leaves the app only when the page has nowhere to go (ADR-288) |
| Edge-to-edge | `enableEdgeToEdge()` + `windowLayoutInDisplayCutoutMode=shortEdges` + `viewport-fit=cover`; the UI can read `env(safe-area-inset-*)` (also exposed as `--rein-safe-area-*`) |
| Cleartext dev traffic | Noise end-to-end encryption with the daemon key pinned; the release network security config and iOS ATS allow ws:// to LAN, `.local`, MagicDNS and CGNAT/Tailscale candidates (see below) |
| First run | Home's **No computer connected** state and the **Add a computer** screen (`apps/ui/src/features/remote/AddComputerPage.tsx`); `apps/ui/src/lib/platform/mobile.ts` consumes deep links and secrets before React mounts (ADR-083) |

Notifications are not sent by the mobile build yet. Settings → Notifications says so instead of
showing switches that would do nothing; the desktop app and the browser send them through the
Tauri notification plugin and the Web Notification API. Wiring the same choices to Android and
iOS needs the notification plugin and its platform permission flow, which is a later pass.

The launch screen, window and WebView start on Quiet's light or dark ground, following the
system. The page applies the saved theme. Android keeps the starting window and iOS covers the
WebView until the first screen has painted (inbox rows, an empty state or another screen), for
at most 1.5 seconds even if the page fails. The iOS cover absorbs taps until it is gone. This
signal is independent of the longer health check for interface updates (ADR-304).

The phone opens on its thread list every time, the way T3 Code's app does (ADR-083). There is no
setup screen in front of it:

- A phone signed in to rein-connect with a computer it may use, a direct LAN/Tailscale pairing or
  a stored daemon pairing goes straight to home, connected to all of them at once
  ([computers.md](computers.md), ADR-115). The transport reconnects on its own, and the phone says
  nothing about it for 3 s. Then a loading toast says "Reconnecting to atlas" ("Connecting to atlas"
  on a first connect that has saved threads to show); a phone with no network skips it. If it still can't reconnect after 10 s, a
  toast says so ("Can't reconnect to atlas", with the cause when it says more, such as "This device
  is offline") and offers **Retry now** unless the phone has no network; it goes away when the connection comes back (ADR-160).
  Only a problem the person must fix, or a connection rein stopped retrying, shows as a line under
  the title, with the one action that helps and **Details** ("Sign in again to reach atlas", "atlas
  no longer accepts this device"; docs/ux.md, ADR-092).
- When the app comes back to the foreground, the shell's Tauri `Resumed` window event dispatches
  `rein-app-resumed` into the webview. The event says how long the app was away
  (`detail.pausedMs`, measured from the `Suspended` event on a clock that keeps counting while the
  phone sleeps: `CLOCK_BOOTTIME` on Android, `CLOCK_MONOTONIC` on iOS). A short trip, under 10 s
  (the photo picker, the camera, a permission dialog, the sign-in browser, a code copied from
  another app), only gets a cheap request with a 3 s deadline, the same as a short page switch. A
  longer one, or a resume that does not say (the launch's own), asks the transport to re-dial and
  race a replacement socket beside each path, then sends the same check (ADR-113, ADR-221).
- iOS suspends an app almost as soon as it leaves the screen. Leaving rein starts a short
  background task (`ReinAppLife.swift`, named `rein-short-trip`), ended when the app is active
  again or when iOS says time is up (about 30 s), so a trip of a few seconds keeps the app
  running. If WebKit suspended the page's sockets anyway, the cheap check above finds out within
  3 s and reconnects. Whether WKWebView's sockets stay up during the task is still to be checked
  on a device.
- When the system runs short of memory (Android's `onTrimMemory` at `RUNNING_LOW` or
  `RUNNING_CRITICAL`, sent before Android 14 and again from API 38; `MODERATE` or `COMPLETE`, sent
  only before Android 14; `onLowMemory`; or an iOS memory warning), the shell dispatches
  `rein-memory-pressure`. The app then lets go of every kept thread log it can read again, on
  every computer, keeping the thread on screen and any thread that needs the person (a message on
  its way, an unanswered approval or question), and clears cached code highlighting
  (`lib/platform/memoryPressure.ts`). `TRIM_MEMORY_BACKGROUND` is different: on Android 14 to 17
  it is the only level still sent, and it comes after an ordinary trip away from the app, so it
  dispatches `rein-memory-trim`, which drops only the logs that were read ahead and whatever is
  over the size budget. Logs the person opened stay, so switching threads after coming back is
  still instant (ADR-114). Kept logs also have a size budget, 24 MB on the
  phone (96 MB elsewhere), besides the count caps; past it the read-ahead logs go first, then the
  least recently opened. A dropped thread opens from its saved copy and is read again.
- On Android, if the system kills the WebView's renderer for memory, or it crashes, the app no
  longer goes down with it (which Android vitals counts as a crash). `MainActivity` wraps wry's
  WebView client (`RendererGuardClient`, forwarding every other call unchanged) and handles
  `onRenderProcessGone`: in front, after the app has run for 30 s, it restarts in a new process as
  a cold start would; in the background, or right after start, it just ends, and the next open is
  a cold start. Drafts are already saved when the page is hidden.
- On Android the page keeps running after the app is put away. Once it has been hidden for 30 s
  the app counts as put away: the computer in front probes at the background rate (every 60 s)
  like every other computer, thread changes wait in a bounded queue instead of being folded every
  250 ms, and the periodic save of threads to the phone stops (the save on hide already ran).
  A computer whose connection drops meanwhile is not dialed again, whatever the network does, unless a
  reply, a new thread or an upload of yours still waits for it (ADR-297).
  Alerts still arrive through FCM. The page shown again, or the shell's resume event, brings it all
  back at once (ADR-221).
- Android also tells the app when the default network changes or when a background block on it
  (Doze, app standby, Data Saver) lifts. The WebView's own `online` event misses a lifted block,
  so `MainActivity` registers a network callback and dispatches `rein-network-changed`, which the
  client handles like `online` and re-dials at once instead of waiting out its backoff. The app
  declares `ACCESS_NETWORK_STATE` itself rather than relying on Firebase's manifest.
- On iOS, `ReinAppLife` sends the same event when a usable network returns or the preferred
  interface changes. It ignores the first report, waits half a second for changes to settle and
  defers the signal until the app is active. A new native release is required for this signal.
- A phone with none of them shows **No computer connected** on home, one sentence and **Add a
  computer**. No socket is opened, and nothing calls it offline or an error.

Home shows the threads this phone saved from that computer at once, before the connection is up
and with no network at all, marked as saved (`AppState.savedData`) until the computer answers. The
other computers of the account are there at once too, each with its own saved threads (ADR-297):
`savedMachines.ts` keeps their names, addresses and pinned daemon keys from the last account read, for
that account and device only. A computer removed here, last seen switched off or no longer trusted for
that key is left out, and the next account read decides again.
Saved threads are bound to each computer's identity: its rein-connect machine, or a direct
pairing's pinned key, and then the daemon's journal id from its `hello`; a computer reached only by
address shows its saved threads only once it answers with its journal id. Opening a saved thread shows its saved copy (tool
calls without their arguments or output, a built-in file tool with its path or pattern; credentials redacted), then reloads it whole from the computer, which
replaces the saved copy once it has arrived. The copy is bounded to
the 50 most recently opened threads per computer, 2 MB each and 50 MB in all, and forgotten after
30 days, on sign-out or account deletion, and when the computer or pairing is removed or replaced
(ADR-094). Computers behind the one in front are saved too, by the same rules: at most every 30 s while
something changes on them, and at once when the app is hidden or closed.

The images looked at in those threads are kept beside them (`lib/store/cache/imageCache.ts`, ADR-297), by
content address, so they draw after a restart and offline: 64 MB on a phone, 128 MB elsewhere, 8 MB each,
full images dropped before thumbnails and the least recently used first. They go in every way the saved
threads go, and a download that a sign-out overtakes stores nothing. Nothing is kept for a computer added
over SSH, for the device's own daemon or in the demo.

Opening a thread asks the computer for it at once, at the same time as the saved copy is looked
up, and asks for the transcript only: the copies of the thread's summary that make up most of a
long history are left out (`skip_summaries`, ADR-101). Pressing a thread in the list starts that
read before the open lands, and a thread opened before stays in memory and follows live events,
so it opens with no wait. If the thread screen fails to draw, it shows its header, what went
wrong and **Retry** rather than a blank screen.

`apps/ui/src/lib/platform/phoneStart.ts` makes that decision from the boot configuration, and
`apps/ui/src/lib/platform/mobile.ts` runs before React to consume deep links and load the secret
store. Both only act inside a Tauri mobile WebView (`__TAURI_INTERNALS__` plus a mobile
user-agent), so desktop and browser builds are unchanged. In development, `?shell=phone` makes a
browser stand in for the phone app.

## Why the Android build runs in WSL

The desktop Windows build exists because Tauri's Linux window stack (WebKitGTK) is not installed
here; Android has no such constraint. The Linux side already has the Android SDK at
`~/Android/Sdk` (build-tools 36/37, platform `android-37.0`, NDK 27.1.12297006) and the Rust
Android targets, while a Windows build would have to mirror the worktree off `\\wsl$` first, as
`scripts/desktop-build-windows.sh` does, and would need a second Rust target installation. The
script therefore:

1. downloads Temurin JDK 21 into `~/.local/jdk` when no JDK is present (no `sudo` needed);
2. builds the APK in place with Gradle and the Linux SDK/NDK;
3. uses the **Windows** `adb.exe` only for device operations, because the emulator runs on
   Windows.

That keeps the slow path (Rust + Gradle) on a filesystem and toolchain that support it and keeps
the device path where the device actually is.

## Android: first run

Prerequisites (all present on the current development machine):

- Bun 1.5.0, Rust 1.100.1 with `aarch64-linux-android`, `armv7-linux-androideabi`,
  `i686-linux-android`, `x86_64-linux-android`.
- Android SDK with platform `android-37.0`, build-tools 36, NDK 27.1.12297006.
- A JDK 21. `scripts/mobile-android.sh` downloads Temurin 21 into `~/.local/jdk` if `JAVA_HOME`
  is unset.
- On Windows: Android Studio's emulator and `adb.exe`, plus an AVD (default
  `Medium_Phone_API_36.0`).

```sh
# Generate src-tauri/gen/android and apply the native overlay (rarely needed;
# `build` and `run` do it automatically when the project is missing).
scripts/mobile-android.sh init

# Build a debug APK per ABI: x86_64 for the emulator and aarch64 for phones.
scripts/mobile-android.sh build

# Restrict the build to one ABI when iterating.
REIN_ANDROID_TARGETS=x86_64 scripts/mobile-android.sh build

# Run the app's JVM unit tests (app/src/test) after a build. Use the same
# REIN_ANDROID_TARGETS as the build so Gradle reuses what it compiled. It never
# generates or deletes the project: without a build it stops and says so.
REIN_ANDROID_TARGETS=x86_64 scripts/mobile-android.sh test

# Start the emulator if needed, start a fake-harness daemon, wire adb reverse,
# install, launch with a pairing deep link, wait, screenshot and dump logcat.
scripts/mobile-android.sh run

scripts/mobile-android.sh screenshot inbox.png
scripts/mobile-android.sh logs
```

`gen/android` is generated and ignored by git. The parts rein owns live in
`apps/mobile/native/android/` and are copied over the generated project on every `init`, `build`
and `run`. This is the same pattern the repository already uses for generated protocol
bindings: the source is checked in, the generated tree is not. The overlay manifest carries the
`rein://` `<intent-filter>` inside the `DEEP LINK PLUGIN. AUTO-GENERATED` comment block:
`tauri-plugin-deep-link` rewrites that block from `plugins.deep-link.mobile` whenever its build
script runs, and the filter survives when cargo decides the plugin is already up to date.

`test` needs a project that `build` has built: the Rust build writes `tauri.settings.gradle`,
without which Gradle cannot configure the project. The unit tests themselves need no Rust
library, emulator or Firebase project, and running them does not rebuild the Rust. CI's
`mobile-android` job runs `build` and then `test`, so a failing Kotlin test (for example
`PushResourcesTest`, when a language misses an alert string) fails the job.

## How the emulator reaches the daemon

```
Android app ──ws://127.0.0.1:47800/ws──▶ emulator loopback
        │
        ▼ adb reverse tcp:47800 tcp:47800
Windows adb server ──▶ Windows 127.0.0.1:47800
        │
        ▼ WSL2 localhost forwarding
WSL2 reind (127.0.0.1:47800)
```

`adb reverse` is preferred over the emulator's `10.0.2.2` host alias because the resulting URL is
identical to the desktop and browser URL (`ws://127.0.0.1:47800/ws`), so a pairing token copied
from `reind token` works everywhere without editing. Run `reind serve --bind 0.0.0.0:47800` and
pair against `ws://10.0.2.2:47800/ws` only when `networkingMode=mirrored` or
`localhostForwarding` is disabled in `.wslconfig`.

`scripts/mobile-android.sh` verifies the whole path: it checks `/healthz` from WSL, then from
Windows through `curl.exe`, before launching the app.

## Cleartext candidates on mobile

The daemon has no TLS listener. Confidentiality, integrity and authentication
come from the Noise session, whose daemon static key is pinned from the pairing
payload ([ADR-010](decisions.md#adr-010-noise-e2e-between-device-and-daemon-the-relay-sees-metadata-only),
[ADR-031](decisions.md#adr-031-one-noise-ik-handshake-per-path-pinned-daemon-key-and-device-allowlist)).
A `ws://` candidate therefore adds no exposure: an on-path observer sees opaque
Noise packets, and an impostor cannot finish the handshake without the pinned
key. Only the relay candidate uses `wss://`, and the relay forwards Noise packets
too.

Both mobile OSes ship a policy that would otherwise veto the plaintext
candidates a phone needs — the daemon on the LAN, a `.local` name, a MagicDNS
name or a Tailscale/CGNAT address — and silently leave only the relay:

- **Android** (`apps/mobile/native/android/app/src/main/res/xml/network_security_config.xml`)
  permits cleartext in the release base config. `<domain-config>` can name exact
  hosts and IP literals but not IP ranges, so RFC 1918, `100.64.0.0/10` and
  `.local`/MagicDNS cannot all be expressed there. The debug source set keeps
  its own permissive config.
- **iOS** (`apps/mobile/src-tauri/Info.plist`, merged by Tauri) sets
  `NSAllowsLocalNetworking` for unqualified names and `.local`, and lists
  `.local` and `ts.net` as `NSExceptionDomains` so MagicDNS works. ATS matches
  DNS names, not address ranges, so private and CGNAT IP literals cannot be
  excepted with CIDR keys. Whether iOS 17 admits a raw `ws://` connection to
  such an address is unverified: iOS apps are built only by the macOS CI job,
  which does not run them. This is an accepted limitation; a phone that cannot
  reach an IP candidate uses the relay.

`apps/ui/src/lib/client/secure.test.ts` checks both checked-in configs and the
candidate-URL builder, so a future "tighten the release policy" change fails a
test instead of quietly breaking direct mobile access.

## A rein-connect server behind a private CA

The Android app trusts the certificate authorities you installed on the phone (Settings → Security →
Encryption & credentials → Install a certificate), as well as the system's. A self-hosted
rein-connect whose certificate comes from such an authority then works as it does in Chrome.

Know what that costs. Whoever holds the key of an authority on your phone (an employer, a school, a
debugging proxy) and controls its network can read and change what the app exchanges with rein-connect,
**including your sign-in**, and could then point the phone at another computer in your account's name.
It also turns off Android's certificate transparency check for this app. Agent sessions keep their own
encryption, and a computer paired with `reind pair --direct` does not depend on rein-connect at all.
Install only an authority you control, or use a certificate from a public one
([ADR-270](decisions.md#adr-270-android-shares-land-in-a-draft-through-a-private-inbox-and-the-app-trusts-cas-the-person-installed)).

On an iPhone, install the root as a profile and turn on full trust for it under Settings → General →
About → Certificate Trust Settings. The app needs nothing else.

## Pairing

**Add a computer** (home's empty state, or Settings → Hosts → **Add a computer**) offers three
ways in, in this order, as T3 Code's Add environment screen does. Tailscale is not a separate
choice: a computer is reached over its LAN or tailnet address whenever it can be.

1. **rein-connect.** Sign in (the provider opens in the system browser and returns through
   `rein://callback`, as on the desktop app). The phone connects to every enabled computer on the
   account by itself and lists their threads in one inbox (ADR-115); the account's computers are
   listed here with their status, and tapping one brings it to the front. A computer signed in to rein-connect is reached directly or over Tailscale when it
   can be and through the relay otherwise (`direct < tailscale < relay`, see `transport.md`). The
   **Server** row changes the relay before sign-in. Every computer signed in to the same account
   is ready to use: the phone needs no QR code, typed code or code comparison for it (ADR-097),
   because rein-connect links the account's devices and vouches for the computer's key. A computer
   that signs in later appears in the list, and a phone that signs in later can use the computers
   already there. That needs a computer whose rein version links devices: an older one, or any
   computer on an older rein-connect that does not link devices, keeps the code check, and one this
   phone was never paired with reads **Not paired with this phone**, and tapping it says how to pair: run
   `reind pair` on that computer, then scan its QR code or type its code (steps 2 and 3), compare
   the code, and approve the phone on the computer. If rein-connect cannot say whether this phone is paired with a computer, nothing is
   saved: the screen reads **Couldn't check {name}** and offers the same pairing steps and
   **Retry**. The computer in front reads **In use** in green only while it is connected. If you
   opened a pairing link before signing in, it is kept, and after sign-in this section offers
   **Continue**; a sign-in that fails meanwhile still says why.
2. **Scan a QR code.** Accepts the QR a computer shows under Settings → Hosts → **Pair through
   relay** (`rein://pair?c=&m=`, which needs rein-connect sign-in and ends on the code check), the
   QR `reind pair --direct` prints for a LAN or tailnet computer (`rein://pair?e=&d=&p=`, no account
   needed), and in debug builds a daemon-token link. The camera opens behind a frame with a
   **Cancel** button; cancelling just closes it. If the camera permission was refused (on Android,
   the first **Don't allow** as well as a lasting one), the screen says so and offers **Open
   Settings**.
3. **Paste a link or type a code.** One field: a `rein://` link is handled like a scan, and the
   8-character code under a rein-connect QR (`ABCD-EFGH`) is claimed with your rein-connect
   session, so it asks you to sign in first when you have not.

Every link and code is decoded in full before anything changes: a rein-connect QR whose daemon
key is cut short, or a direct link whose keys the transport's own decoder (`parse_pairing`)
refuses or whose address it could never dial, is reported and leaves the computer in use, any
pairing and any token as they were. A direct link has one gate, `readDirectLink` in
`lib/platform/mobile.ts`, for cold and warm links, scans and pastes alike, and storing a direct
pairing takes only the value it returns.

A pairing link opened from outside the app (a tapped link in a browser, chat or email, or the
system camera) never pairs, claims or switches anything by itself (ADR-230). The app opens **Add a
computer** with a card at the top that names the computer and where it is: the address of a direct
link (and the name the link gives itself, which whoever made the link chose), or the rein-connect
server of a relay link. A relay link's computer goes by its name only when it is already on your
account; otherwise the card is titled by the server and shows the id the link gives under
"Machine in the link". It says whether the computer is new, is the one you already paired, or takes
the place of the computer you paired by link (or one still being paired), and that your
rein-connect computers stay connected. For a relay link it says when you will have to sign in first
or when the link names another rein-connect server than yours. Nothing changes until you tap
**Connect** or **Pair**, which goes through the same steps as a scanned QR; **Don't connect**
forgets the link. If the computer you use changed after the card appeared (you paired another one
meanwhile), the tap does not act: the card is redrawn with the new facts and waits for a fresh tap,
and pairing another computer by link from Add a computer drops the card. A link that arrives while
the app is hidden (the phone locked or rein in the background) waits until you are looking at the
app. A link that cannot be used is reported and never offered: a direct link the decoder refuses,
and a relay link with a missing or damaged key or a time that has passed.
A QR you scan, or a link you paste, inside Add a computer is already your choice, so it is used
straight away as before.

A claim always opens the code check (`/pairing`) once, even for a computer of the signed-in
account: a QR or typed code is a pairing, and the host shows its half of the code (ADR-097). Only a
tap on a computer the account vouches for (`account_trusted`) skips it. Its **Back** only leaves: the code stays pending,
nothing is revoked, and Add a computer shows **Finish pairing with {name}** with **Compare code**
and **Not now** (nothing is saved or revoked, and the computer stays unusable; see below). Once
you confirm the code, the computer is saved and waits for the host's approval; Back still leaves,
and the note reads **Waiting for {name}**. Only a completed handshake with that computer ends the
wait: if you pick another computer meanwhile, it ends quietly, and nothing is reported as paired.

Claiming a pairing links the phone on the relay before the code is compared, so the phone
keeps its own list of the computers whose code it compared (`rein.remote.verified`, with each
daemon's key; no secrets) and uses a rein-connect computer only when it is on that list with the
key it publishes now, or when rein-connect marks it `account_trusted` (ADR-097). A trusted
computer is added to the list with its published key when it is picked, and a new key it
publishes later replaces the pinned one. **They match** adds the computer; revoking the phone empties the list. Any
other computer (a claim still on its way or whose answer was lost, one set aside with **Not
now**, a retried QR, a host that changed its key) is not used: picking it from any list reopens
its code check when this session still has it open, and otherwise says to compare the code first
and offers to pair again. Its row on Add a computer reads **Code not compared yet**, and **Not
now** only hides the reminder note. Open checks last until the app reloads or restarts; the list
lasts. The first time a phone runs this version it starts the list from the computers it was
already linked to, so pairings made with earlier versions keep working; a pairing started before
that list exists waits for it. The demo never writes the list.
Starting another pairing ends the previous check at once: an approval that lands afterwards says
nothing and leaves you where you are, and **They match** on that older check saves nothing until
you open it again.

Once a computer is set, the app goes back to home, where the line under the title shows it
connecting. Picking a computer and a direct pairing rebuild the client in place, with no page
reload. In demo mode, direct pairings and **Connect by URL** are refused: the demo keeps
nothing, and pairings live in the Keychain or Keystore.

**Connect by URL** (a daemon URL plus the token `reind token` prints) appears under the same
screen only in debug builds: `bun run dev`, and the debug APKs `scripts/mobile-android.sh build`
makes with `VITE_REIN_DEV_CONNECT=1`. Release builds never show it and refuse a daemon link
pasted or scanned there.

The emulator workflow launches its debug APK with a deep link, which only debug builds accept:

```text
rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=<token>&launch=<time>
```

The script adds a `launch` value the app ignores, so each run's link is new (see below).

- Cold start: `am start -a android.intent.action.VIEW -d 'rein://connect?…' dev.spwnd.rein` (what
  the script does).
- Warm start: the deep-link plugin delivers the URL; the shell forwards it to the WebView as a
  `rein-deep-link` DOM event. A link that cannot be used is reported in a toast, cold or warm
  (a cold-start failure waits until the app is up to show it).
- Reused from the Android Keystore on later launches.

Each launch link is acted on once. The plugin keeps answering `getCurrent` with the launching
link (and on Android with each newer one) for as long as the activity lives, and a reload, such as
leaving demo mode, does not end it; nor does Android killing the process, since reopening the app
from Recents recreates the activity from the intent that first opened it. So boot passes the links
it reads from the shell through `lib/platform/deliveredLinks.ts`, which drops the ones already
delivered. It keeps fingerprints, never links (they carry secrets, ADR-038), the newest 20: links
that change stored state (pairings, sign-in callbacks) in `localStorage`, which outlives the
process, and thread links in `sessionStorage`, so a reload does not reopen a thread but a later
alert for the same thread, tapped after the app was closed, still does. A reload or a restored
process therefore never retries a burned direct-pairing secret or puts back a computer the person
has since replaced. A link delivered while the app runs (`rein-deep-link`) is a fresh choice: it is
always acted on, even one seen before, and recorded so the next start does not act on it again.

A direct or rein-connect pairing link is recorded when you answer its card instead (**Connect**,
**Pair** or **Don't connect**, or pairing another computer from Add a computer), not when it is
read: it only shows a card, so showing it again is safe. If the app is killed before you answer,
opening the same link again offers it again rather than doing nothing. Once answered, it stays
answered. A pairing link that cannot be used is recorded when it is reported, so it is said once.

On Android, `MainActivity` also drops the old intent when Android relaunches a killed app from
Recents (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`): it swaps in a plain launcher intent before Tauri
reads it, so reopening the app after an alert opened it shows home rather than that old thread
(ADR-221). A fresh tap on the same alert still opens it.

A thread link names the computer the thread is on, `rein://thread/<machine>/<thread>` with each
part percent-encoded, when the alert came from a Connect that knows it (ADR-221). The app opens the
thread on that computer, bringing it to the front, instead of asking the computer in front for a
thread it does not have. On a cold start the account's computers may not be connected yet, so the
tap waits for its computer (up to 20 s, and only until the person opens something else); a
computer this phone never connects to shows "This thread isn't on this device". The older bare
`rein://thread/<thread>` link still opens on the computer in front.

A release build refuses a daemon link, cold or warm, and says why: any page or app could open one,
and a bearer token in a link also leaks through link history and share sheets (ADR-230). Nothing
is stored, so it can never take over later either. In a debug build the link is the emulator
script's launch, so like **Connect by URL** it replaces every other computer.

The token is not kept in the URL: the adapter writes it to the platform secret store (Android
Keystore / iOS Keychain behind `secret_*`) and rewrites the URL with only the non-secret
`?daemon=`. A `?token=` bootstrap value is consumed on boot and stripped from the address bar;
legacy `localStorage` copies are migrated and deleted (ADR-041). OIDC callbacks are registered
under the same scheme and forwarded to the remote store. A direct pairing link is kept in the
secret store until the Noise transport pairs and pins the daemon key.

### QR format

A pairing QR is the deep link itself. The three shapes:

```text
rein://pair?c=<relay>&m=<machine>&k=<daemon key>&p=<scopes>&e=<expiry>   rein-connect
rein://pair?e=<endpoint>&d=<daemon key>&p=<one-time secret>                direct (reind pair --direct)
rein://connect?daemon=<ws url>&token=<token>                              daemon (debug builds only)
```

The scanner accepts QR codes only and hands the text to the same parser as the paste field, so a
scanned link is never trusted differently from a typed one.

## Demo mode (app review)

App Store and Google Play reviewers have no computer running `reind`, so the app has a demo
mode that runs entirely on the phone against the same mock daemon `?mock=1` uses in
development (ADR-069). Nothing in it goes over the network: no relay, no daemon, no push
registration.

To enter it from a fresh install:

1. On home (**No computer connected**), tap **Add a computer**.
2. Under **rein-connect**, tap **Change** on the **Server** row, replace the URL with
   `demo.example.com` and tap **Use**.

The app restarts signed in as **Demo reviewer** (`demo@example.com`) with one online computer
(`atlas`), one project (`demo-app`) and five sample threads. Sending a message gets a streamed
sample reply. Any spelling of the URL works (`https://demo.example.com/`, any case);
`example.com` is reserved by IANA, so it can never be a real relay. A `rein://pair` link that
names that relay starts the demo too once you tap **Pair** on its card, as does
`?connect=demo.example.com` in a browser.

A **Demo mode** strip stays at the top of every screen. **Exit demo** (or **Sign out** in
Settings → Account & relay) restarts the app where it was before: the relay URL that was in
the field, and home's **No computer connected** on a fresh install. The demo keeps what it
stores apart from everything else on the device, and leaving it removes that. So it shows
nothing of your real computers, threads or drafts, and changes nothing of them (ADR-321). It
never reads or writes the secret store. Device notifications say "Not available in demo mode."
and their switch is off; relay calls refuse with the same words.

The same works in the desktop app and the browser: Settings → Account & relay (or Settings →
Hosts) → Relay → `demo.example.com` → Use.

## Native notes

- **Keystore.** `SecretStorePlugin` generates a non-exportable AES-256 key in the Android
  Keystore, encrypts each value with a fresh GCM IV, binds the logical key as AAD and stores the
  ciphertext in private SharedPreferences. A key invalidated by a lock-screen change is dropped
  so the app can pair again. There is no biometric prompt yet; the key is Keystore-backed, which
  is the Phase 3 requirement, and a `BiometricPrompt` gate can wrap reads later without changing
  the Tauri command surface.
- **Back.** `MainActivity` installs an `OnBackPressedCallback` that asks the page
  (`window.__reinBack()`, `lib/platform/goBack.ts`, ADR-260 and ADR-288). The page closes its newest
  open layer: a sheet, dialog, menu or picker, then the terminal, the find bar, the new-thread draft, a
  pull request or issue shown in place of its list, a thread selection or the QR scanner. One that
  refuses to close still takes the press. With nothing open it returns to the screen before, or goes to
  the screen above when an alert or a link opened this one. It answers false only at the root, or while
  this device waits for approval. Android 8 to 11 then move the task to the background, as Android 12
  and later do by default. A change of display density, layout direction or navigation device also
  keeps the same activity. The iPhone and iPad app calls the
  same function for a swipe from the left edge (`lib/platform/edgeSwipe.ts`).
  A new full-screen layer that is not one of the shared popups registers with `useBackLayer`; an
  on-screen back control uses `goUp` or `leavePage`, never `navigate`; a new route gets its place in
  `parentRoute` (`lib/router.ts`).
- **On-screen keyboard.** `lib/platform/keyboardInset.ts` measures what the keyboard covers and sets
  `--rein-keyboard` on `<html>`; the root and every fixed surface take it off their height.
  `data-keyboard="open"` hides the tab bar and drops the bottom safe area, which fixed surfaces read as
  `--safe-bottom`. `data-keyboard-tight` is set when little is left over the keyboard (under 320 px, or
  400 px in the phone layout): a thread then shows only the box being typed in and its controls. Rules
  that ask where the typing is use `data-typing`, not `:focus-within`: iOS blurs the field before a tapped
  button hears its click. On Android `MainActivity` ends its content above the keyboard itself, because
  edge to edge `adjustResize` no longer does and older WebViews say nothing; the page then has nothing to
  take off. Android keeps the header still. The composer shares a WebView with the header, so a
  native translation would move both. Animating the composer alone needs timing in the page.
  Debug builds on iOS trial motion with the keyboard (ADR-304). iOS reports the height and timing
  of a docked keyboard so the thread can lay out once and move its dock and stream by transform. The
  viewport takes over again on touch, rotation or after the change. With reduced motion or no
  timing information the existing inset handling stands. Before enabling this in store builds,
  check a cancelled and a completed interactive dismissal, rapid reopen, an iPad floating and split
  keyboard, an external keyboard and its toolbar, rotation, the thread header and tail, and tapping
  Send as the keyboard closes.
- **Touch feedback.** A long press that opens a thread menu, a row lifted in Arrange threads
  and an edge swipe that reaches the back threshold each get one light tap. Code comparison
  pairing signals success on approval or an error on timeout. The app uses the system feedback
  setting. Older shells without the optional `haptic` command remain quiet.
- **Optional hardware.** The manifest declares the camera and the microphone optional, or Google
  Play hides the app from tablets and Chromebooks without them: pairing also works by link or code,
  and dictation is optional. `camera.any` replaces the scanner plugin's own entry, which requires it.
- **Keyboard corrections.** The shared `Input`, `Textarea` and command search turn capitalization
  and autocorrect off for text that is not prose (`spellCheck={false}`, or a search, URL or email
  type). A raw `<input>` for such text sets `autoCapitalize` and `autoCorrect` itself
  (`styles/literalInputs.sweep.test.ts` checks).
- **Network security.** The Noise session, not the socket, is the security boundary: the
  daemon key is pinned from the pairing payload and an on-path observer sees only opaque
  packets, so a `ws://` candidate adds no exposure ([ADR-010](decisions.md#adr-010-noise-e2e-between-device-and-daemon-the-relay-sees-metadata-only),
  [ADR-031](decisions.md#adr-031-one-noise-ik-handshake-per-path-pinned-daemon-key-and-device-allowlist)).
  Release builds therefore permit cleartext in the Android base config so LAN, `.local`,
  MagicDNS and CGNAT/Tailscale candidates work; see
  [Cleartext candidates on mobile](#cleartext-candidates-on-mobile) above. `wss://` remains
  the relay's transport and adds defence in depth there, not a requirement for direct paths.
- **Icons and id.** `dev.spwnd.rein`, product name `rein`, min SDK 26, target SDK 37. The
  launcher icons (`mipmap-*`, an adaptive icon on the `#0D1017` tile) and the white
  notification icon (`drawable-*/ic_stat_rein.png`) live in the overlay under
  `apps/mobile/native/android/app/src/main/res/`. iOS takes its AppIcon set from
  `apps/mobile/src-tauri/icons/ios/` through `scripts/mobile-ios-icons.sh`, run after every
  `tauri ios init`. Every icon is generated from the SVGs in `design/brand/`.

- **Interface updates.** A release build downloads signed newer builds of the web interface and
  runs them from the next start, with the built-in interface as the fallback; a debug build never
  checks. See [mobile-ota.md](mobile-ota.md).
- **Updating your machines from the phone.** Settings → Hosts & devices (Machines) and
  Settings → General → About offer **Update** for any machine behind the newest release that
  machine's own feed offers, so a phone on an older store build can still update a desktop or a
  server ([ADR-138](decisions.md#adr-138-each-machine-reports-its-own-newest-release-and-settings--harnesses-updates-every-machines-harnesses),
  amending ADR-095). Settings → Harnesses lists every machine on the account with its harness
  versions, a per-machine **Update all** and one **Update all harnesses**; each other machine is
  reached through a session of its own while the page is open, and a device without admin access
  there sees versions only. An update keeps going on its machine when the phone switches
  machines or leaves the page; if the phone's connection drops meanwhile, the row says it lost
  track of the update instead of spinning, and **Check again** reads where it stands.

## Sharing into rein

On Android, choose **rein** in another app's share sheet to start a thread with a link, some text, a
screenshot or up to 10 files. rein asks which project it is for and puts it in that draft, under anything
already there. If you start, stash or replace that draft while rein still reads the files, the share goes to
the draft's stash, and a notice says so. Nothing is sent until you press Start.

- rein takes images, text files, PDFs, archives (`zip`, `gz`, `tar`), JSON, XML, YAML and files of no known
  type, up to 50 MiB each and 100 MiB waiting at once. It says how many items it left out.
- Text over 2,000 characters becomes a text file, like a long paste.
- If the other app does not hand a file over within two minutes, rein goes on without it and says so. Later
  shares do not wait for it.
- With no computer connected, the share waits. It also survives the app being closed or killed: rein asks
  again at the next start, for what is not in a draft yet, for up to seven days.
- Close the project list and you can pick again for ten seconds; then the share is dropped.

How it works: `MainActivity` hands `ACTION_SEND` and `ACTION_SEND_MULTIPLE` to `ShareIntake.kt`, which copies the
streams into `ShareInbox.kt` and dispatches `rein-share-received`. The page reads the inbox with `shared_pending`
and `shared_read`, and lets go with `shared_done` or `shared_discard` (`features/share/flow.ts`). To try it:

```sh
adb shell am start -a android.intent.action.SEND -t text/plain \
  --es android.intent.extra.TEXT "https://example.com" dev.spwnd.rein
```

**iPhone: not yet.** The next step is a share extension, which is its own target with its own bundle id
(`dev.spwnd.rein.share`). It needs:

1. an App Group both the app and the extension belong to, for the inbox (an extension cannot write into
   the app's own folder), added to both App IDs;
2. an App Store provisioning profile for the extension, and new ones for the app, from the owner's Apple
   account ([What TestFlight needs](#what-testflight-needs-from-the-owner)), with the CI secret that goes with it;
3. the target itself, added after `tauri ios init` the way `scripts/mobile-ios-notifications.sh` adds the
   notification extension, applying the same limits as `ShareRules`;
4. the four `shared_*` commands answered on iOS too, and `shareInboxBridge()` opened to it.

## Agent alerts

Phone alerts when an agent finishes, fails, needs approval, asks a question or
stops at a limit are documented in
[mobile-notifications.md](mobile-notifications.md), on Android and iOS alike,
including the exact metadata that leaves the daemon, the Firebase setup for
Android and the APNs key an iOS relay needs. They go through Connect and are
off until both the machine switch and the phone's own switch are on. The iOS
shell's native push plugin (`ReinPush`) lives in the same local Swift package as
the Keychain store and exposes the same commands as the Android `PushPlugin`, so
the shared UI has no platform branch beyond detecting the phone.

## iOS

iOS is configured in `apps/mobile/src-tauri/tauri.conf.json` (bundle id, minimum iOS 16.2,
the first release whose Live Activities carry a stale date, and the `rein` URL scheme via
`plugins.deep-link.mobile`) but **cannot be initialised or built on
Linux**: every `tauri ios` command is macOS-only. The CI job `mobile-ios` runs on
GitHub's `xcode-27` image with Xcode 27.2 (iOS 27.2 SDK), named by `DEVELOPER_DIR`, and does:

```sh
swift test --package-path apps/mobile/native/ios-notifications
swift test --package-path apps/mobile/native/ios-widgets
bun run --cwd apps/mobile tauri ios init --ci
REIN_IOS_WIDGETS=1 scripts/mobile-ios-notifications.sh
bun run --cwd apps/mobile tauri ios build --debug --ci --target aarch64-sim
```

Local builds need Xcode 27 or newer to match. The iOS 27 SDK requires the scene lifecycle, so
`src-tauri/Info.plist` declares a `UIApplicationSceneManifest` naming tao's `TaoSceneDelegate`;
without it iOS stops the app at launch.

The simulator build is unsigned, which is all CI can do without the owner's Apple credentials.
The first `ios init` generates `src-tauri/gen/apple`; it is ignored like `gen/android`.
`scripts/mobile-ios-notifications.sh` then adds the Notification Service Extension that words
alerts in the phone's language, so run it after every `ios init`, locally too
([mobile-notifications.md](mobile-notifications.md#the-notification-service-extension) lists
the App ID and profile it needs). CI runs the alert words' tests with `swift test`, but not the
`native/ios` package's XCTest target (`apps/mobile/native/ios/Tests/ReinPushTests`), which needs
UIKit and the staged Tauri API; those tests are unverified until a macOS job runs them in a
simulator, and the simulator build only proves the Swift and Rust compile.

### What TestFlight needs from the owner

Nothing in this repository can complete an App Store upload without account credentials:

1. **Apple Developer Program** membership for the account that owns `dev.spwnd.rein` (or a new
   bundle id registered in Certificates, Identifiers & Profiles).
2. An **App Store Connect app record** for `dev.spwnd.rein` and the display name `rein`.
3. A **distribution certificate** (`.p12` + password) and a **provisioning profile** for that
   bundle id, or an App Store Connect API key (`.p8`, key id, issuer id) with App Manager access.
4. The **team id**, and in CI: `IOS_CERTIFICATE`, `IOS_CERTIFICATE_PASSWORD` (the Apple
   Distribution `.p12`), `IOS_APP_PROFILE` and `IOS_NSE_PROFILE` (the App Store profiles for
   the app and its extension), `APPLE_TEAM_ID` and the `APPLE_API_*` triple for the upload.
   These belong in the `release` environment's
   secrets ([release.md §4](release.md#4-repository-secrets-and-variables)), never in the tree.
5. A monotonically increasing build number; the release workflow passes the GitHub run number.

### TestFlight upload

The release workflow uses the same `xcode-27` image and Xcode: when the Apple signing secrets are
present it builds with `--export-method release-testing --build-number <run>`, copies the IPA
to `dist/ios/` and runs `packaging/fastlane/ios` lane `beta`, which only uploads. Lane
`distribute` then waits for Apple to process that build (`REIN_IOS_VERSION`, `REIN_IOS_BUILD`)
and sets its notes and testers; it needs no Mac. Both
accept either `APPLE_API_KEY_PATH` (+ `APPLE_API_KEY_ID`/`APPLE_API_ISSUER`) or
`APPLE_ID`/`APPLE_PASSWORD`; `REIN_TESTFLIGHT_GROUPS` and `REIN_TESTFLIGHT_CHANGELOG` are
optional. Without Apple secrets the job still compiles the simulator build and uploads no IPA.
Exact secret names are in [release.md](release.md).

### iOS secret storage

The same `secret_get` / `secret_set` / `secret_delete` commands are implemented for iOS by a
local Swift package at `apps/mobile/native/ios` (`ReinSecretStorePlugin`), linked from
`apps/mobile/src-tauri/build.rs`. It stores values as `kSecClassGenericPassword` items scoped to
the app's service and access group, with
`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, and replaces any existing item rather than
creating duplicates. Key material never leaves the Keychain, and the Rust command surface is
identical to Android, so the UI does not branch on platform. The CI simulator build compiles the Swift
package, which is the only verification possible without a Mac and an Apple account.
