# Getting set up: the Welcome page

The Welcome page takes a new computer from "rein is installed" to "an agent runs here and my
phone can reach it". It opens by itself once, the first time the desktop app starts on a computer
with no threads, and you can open it again any time from **Settings → General → Welcome page**
(it is also at `/welcome` in the web app). The decision record is ADR-116 in
[decisions.md](decisions.md).

## Agents

Each agent rein can run on this computer is listed: Claude Code, Codex, OpenCode and Antigravity.
Beside each is what it needs next.

- **Install** runs the vendor's own installer on the computer. The exact command is shown under
  the row before you press anything, and the output streams in while it runs. **Cancel** stops it
  and everything it started, including a Cancel pressed while rein is still checking the agent
  (then nothing starts). On macOS and Linux the installer leads its own process group; on Windows
  it runs in a job object that ends with it, so `npm` or `node` started by the script stop too.
  None of the installers uses `sudo`; stdin is closed, so a script that asked for a password
  would fail instead of waiting.

  | Agent | macOS and Linux | Windows |
  |---|---|---|
  | Claude Code | `curl -fsSL https://claude.ai/install.sh \| bash` | `irm https://claude.ai/install.ps1 \| iex` |
  | Codex | `curl -fsSL https://chatgpt.com/codex/install.sh \| CODEX_NON_INTERACTIVE=1 sh` | `$env:CODEX_NON_INTERACTIVE='1'; irm https://chatgpt.com/codex/install.ps1 \| iex` |
  | OpenCode | `curl -fsSL https://opencode.ai/install \| bash` | `npm install -g opencode-ai` |
  | Antigravity | `curl -fsSL https://antigravity.google/cli/install.sh \| bash` | `irm https://antigravity.google/cli/install.ps1 \| iex` |

  rein finds a freshly installed agent without a restart: besides its `PATH`, it looks where each
  installer puts the CLI.

  | Agent | macOS and Linux | Windows |
  |---|---|---|
  | Claude Code | `~/.local/bin` | `%USERPROFILE%\.local\bin` |
  | Codex | `~/.local/bin` | `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin` |
  | OpenCode | `~/.opencode/bin` | `%APPDATA%\npm` |
  | Antigravity | `~/.local/bin` | `%LOCALAPPDATA%\agy\bin` |

- **Sign in** runs the agent's own sign-in.
  - *Claude Code* runs `claude auth login`. On the computer itself, **Open sign-in page** opens the
    page the CLI wanted to open, and the CLI finishes by itself once you approve. From another
    device (the web app, a phone with admin access), the page shows a code: paste it back into
    rein and press **Finish**.
  - *Codex* runs its ChatGPT sign-in through `codex app-server`: the browser flow on the computer
    itself, a device code from anywhere else. If ChatGPT refuses device-code sign-in for your
    account, turn it on in ChatGPT's security settings or sign in on the computer.
  - *OpenCode* and *Antigravity* only sign in interactively. The row shows the command to run in a
    terminal (`opencode auth login`, `agy`). rein can't tell whether they are signed in, so they
    count as ready once installed; the first turn says if they are not.
- **Set up all** installs every missing agent at once, then signs in the ones that need it one at
  a time, since each sign-in needs you.

rein never reads, stores or sends an agent's credentials. It learns that a sign-in worked from the
CLI's exit status and the CLI's own answer (`claude auth status --json`, `codex login status`).
Installing and signing in need the `admin` permission on the computer, so a phone that reaches it
through your account (which has no `admin`, ADR-097) can't install software there.

### Who sees a sign-in's code

A sign-in's link and code (Codex's device code, Claude's code page) are enough to finish that
sign-in with someone else's account, so they go to as few places as possible:

| | Started / finished | Installer and sign-in output | Sign-in link and code |
|---|---|---|---|
| The window or device that pressed **Sign in** | Yes | Yes | Yes, while it keeps `admin` |
| Another window or device with `admin` | Yes | Yes | Only once the one that started it has closed or lost `admin` |
| A device without `admin` (view only, or linked through your account) | Yes | No | Never |

This holds for a device on the LAN and one coming through the relay alike, and for a page opened
later (the list it loads leaves the code out the same way). If the window that started a sign-in
closes or reloads, or its device loses `admin` while the window stays open (a time-limited grant
runs out, or it is paired again with fewer permissions), any window with `admin` can finish it; an
open one is sent the code within a second, without reloading.

"Started / finished" only ever says what happened in rein's own words: "Claude Code could not
finish signing in", never what the CLI printed. A CLI can print a link or a code as it gives up,
so its last words are sign-in output: windows with `admin` see them under the failure, and a
device without `admin` does not. **Cancel** stops the step for everyone,
and the row then shows the agent as it really is: a Cancel pressed after the installer had already
finished still shows the agent installed.

## Your phone

- **Android:** the QR code opens the latest release, which carries the APK. There is no Play Store
  listing yet, so rein links the release instead.
- **iPhone:** the app is not in the App Store yet. The page links the web app on your relay
  (`https://<relay>/app/`), which works in Safari.
- Sign in to rein-connect on the page (the same panel as Settings → Account & relay). Signing in
  on the desktop also makes this computer reachable (ADR-096). Sign in to the same account on the
  phone and the computer is listed there with no code (ADR-097); tap it.

## Projects

The same import as **Add project → Import**: projects and recent conversations your agents already
have on this computer, with the recommended ones checked.

## From install to a working phone

| | Before | With the Welcome page |
|---|---|---|
| 1 | Install the desktop app | Install the desktop app; the Welcome page opens |
| 2 | Install and log in to a harness in a terminal | **Set up all** (install and sign in, in the app) |
| 3 | Find Settings → Account & relay and sign in | Sign in on the same page |
| 4 | Find the phone app (no link anywhere) | Scan the QR code, install the app |
| 5 | Phone: Add a computer → Sign in | Phone: sign in |
| 6 | Tap the computer | Tap the computer |

Every step now happens on one page, in order, with nothing to look up.

A headless computer: (1) `curl … | sh`, which runs `reind up`; (2) open its link on your phone and
approve. Before, it was five: download the archive, unpack it, `reind login --connect <URL>`,
finish the code in a browser, `reind service install`.

## A computer without the desktop app

On a server, a second machine or anything headless (ADR-121):

```sh
curl -fsSL https://rein.spwnd.dev/install.sh | sh
```

The script downloads the latest `reind` for the computer, checks it against the release's checksum,
puts it in `~/.local/bin` (no `sudo`) and runs `reind up`. To use your own relay:
`curl -fsSL https://rein.spwnd.dev/install.sh | sh -s -- --connect https://relay.example.com`.
`REIN_VERSION=2.4.0` picks a version; `REIN_NO_UP=1` installs without running `reind up`.

`reind up` prints a link and a QR code. Open it on any device signed in to your rein account (your
phone is easiest), check that the code matches, and press **Approve**. You can also type the code
in rein under **Settings → Account & relay → Approve a computer**, or use the browser sign-in link
it prints below. Once approved it installs the background service, and the computer shows up on
your devices. Run `reind up` again at any time; a computer that is already signed in goes straight
to the service. `reind up --no-service` signs in only.

## New devices on your account

When a device signs in to your account for the first time, your phone gets an alert and every rein
app shows a notice with **It's me** and **Remove**. Under **Settings → Account & relay**, **Require
approval for new devices** makes a new device wait (up to 10 minutes) until you approve it from a
device that's already signed in: it shows a six-digit code, and the same code appears on your
other devices beside **Approve**. A device nobody approves is removed.

While it waits, the new device learns nothing about your account: it sees only itself and its own
code, not your other devices or another waiting device's code, and it can't reach any computer.
Only your rein apps (phone, desktop, browser) see the codes and can approve; a computer can't.
The code is there so you can tell which device you're letting in; approving takes a device
that's already in, not the code. Any of your apps can approve, the phone included, even though a
phone has only `view` on your computers: letting a device into your account is an account
action, like removing one, not a permission on a computer.
