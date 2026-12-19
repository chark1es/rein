# Changelog

All notable changes to rein are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses semantic versioning.

## Unreleased

### Added

- **The desktop app restarts this computer's daemon when it stops.** A daemon that crashes, runs
  out of memory or is stopped from Activity Monitor or Task Manager starts again on its own, backing
  off when it keeps failing, instead of leaving the app reconnecting until you quit and reopen
  rein. If its data was saved by a newer rein, the app says so and stops retrying (ADR-220).
- **Agents get your login shell's environment.** When rein is opened from the Dock, Finder or a
  launcher, or runs as a launchd service, agents now see the `PATH`, language, certificate bundle
  and SSH agent variables from your shell's startup files, so nvm or Homebrew tools, corporate CAs
  and an SSH agent your shell sets up (1Password, Secretive) work; on macOS the shell's agent takes
  the place of the system's default one. Nothing you set explicitly is replaced; set
  `REIN_NO_SHELL_ENV=1` to turn it off (ADR-220).
- **A window whose page crashed comes back by itself** on Windows, Linux and macOS, waiting longer
  and showing a short note if it keeps crashing (ADR-220).
- **WSL headless install across distributions and Use WSL only mode on Windows.** On a Windows
  desktop with WSL, Settings → Hosts (and the Welcome page) detect installed user distributions
  (skipping Docker, Rancher and Podman helper distros), offer one-click **Install rein in WSL**
  into every distribution with per-distro loopback ports (`47801`–`47899`), passwordless Connect
  sign-in (ADR-096), systemd service installation (or desktop supervision without systemd), and
  updates hooked into ADR-095. Turning on **Use WSL only** runs the chosen WSL distribution as this
  computer without starting the Windows `reind` sidecar, translates Windows drive and `\\wsl$` /
  `\\wsl.localhost` paths in folder pickers and drag-and-drop, and falls back to Windows with a
  plain notice if WSL or the distribution is unavailable. See [docs/wsl.md](docs/wsl.md) (ADR-179).
- **Settings for every computer at once, like T3 Code.** Settings pages for your computers start
  with "Settings for All computers". A setting every computer has (thread and auto-resume rules,
  the worktree branch prefix, memory, rein's tools per harness, the preview tunnel, the submodule
  default) is saved on every connected computer at once and reads Mixed where they differ. What
  each computer keeps for itself (harnesses, projects, scheduled tasks, secrets, forges,
  CLIProxyAPI, text generators, who writes thread titles and commit messages, worktrees) is listed
  in a section per computer. Pick one computer in
  the same menu to change only its settings without switching the computer the app uses; a computer
  that is offline, out of date, unreadable or refuses a change is named. The phone's Settings list
  has the same menu.
- **Move a thread to another computer** from its menu and continue with the conversation,
  local commits and uncommitted changes. Turn on [thread moves](docs/thread-move.md) in Labs
  on both computers first. rein checks that the other computer can run the harness
  before moving the thread.

### Changed

- Reopening rein with a saved ticket now starts cleanly even if the previous connection
  is still open. When a computer's journal changes, old approval requests from a previous
  subscription no longer appear as new notifications.

- **Faster, more reliable computer connect, reconnect, and desktop startup.** Folded plain
  `Noise_IK` `Open`/`Welcome` into a single replay-safe RTT (with `x-rein-handshake` on native
  dials, `/secure?hs=<hex>` on browser/WASM dials, monotonic multipath resume, bounded first-flush
  replays, and full 2.7.0 fallback), wired production `Hello`/`Subscribe`/`ListThreads` pipelining
  into the app store, combined relay open authorization into one Postgres query with a bounded
  ordered audit writer and staggered relay-restart jitter, fixed half-open path outbound frame theft
  on the daemon, made local daemon harness detection non-blocking (with `harnesses_detecting`
  loading state) plus a direct desktop `Ready` signal and token file read, and hardened
  add-a-computer sign-in, approval, and SSH forward startup (ADR-178).
- **One row under the composer.** A thread's computer, harness, stats, context meter and branch now
  share one line under the composer instead of two. When the thread pane is narrow, the stats give
  way one at a time (time to first token first, the token total last), then the meter's label and
  the computer's name; hover, focus or tap the stats to see all of them. The phone's footer is one line
  too, with the context meter at its end.
- **The phone's reply box works like T3 Code mobile's.** In a thread it is one rounded box that
  stays a single row (attach, text, model, microphone, Send) until your text wraps, then puts the
  text on top with the controls under it. Send is always there; with an empty box while the agent
  works, the same button stops the turn. Hold Send to choose Queue or Steer, and type a space in
  an empty box to take the suggested prompt.
- **Memory lives in Settings.** Memory (Labs) no longer has a button in the sidebar footer or a tab
  on the phone. Open it from Settings → Memory → Open Memory, or ⌘K → Memory; the Settings
  sidebar stays beside it with Memory marked, and on a phone it opens from the Settings tab with a
  way back to Memory settings. Links from threads work as before.
- **Manage MCP servers in one list.** Add or import a server in Settings → MCP servers. Search
  by name when you have more than eight, then expand a row to see its tools, change which
  harnesses use it or share it with another computer. New servers open in the list, and
  shared servers show which computer runs them.
- **Change several skills at once.** In Settings → Skills, filter the list and select skills to
  enable, disable or remove together. On a phone, tap Select. If a change fails, the skill stays
  selected with a reason even if you left Skills while the change was running.
- **Full conversations can continue in a fresh session.** rein tries your request once more
  with recent history, including partial replies and command outcomes. After a handoff the agent
  can look up every missing range in the same thread. If an approval blocks recovery, rein
  asks you to answer or dismiss the request.

### Fixed

- **The phone survives running short of memory.** On Android, a WebView renderer the system kills
  for memory (or that crashes) restarts the app instead of crashing it; when the system says it is
  short of memory, on Android or iOS, the app lets go of kept threads it can read again and of
  cached code highlighting. Kept threads also have a size budget (24 MB on the phone), not only a
  count, so a few very long agent threads can no longer fill the WebView.
- **Interface updates reach the phone sooner and are no longer lost to one bad start.** A
  downloaded interface whose start was cut short (the system reclaiming memory, the app swiped
  away) falls back for that start and is tried once more after ten minutes; only a second failed
  start blocks it, and a start that never loaded it does not count. A staged update now also
  applies when you come back to the app after five minutes away, unless you are typing, uploading
  or signing in, instead of waiting for a cold start.
- **On iOS, a few seconds in another app no longer drops the connection** (pending a device check):
  leaving the app starts a short background task, and a short trip only checks the connection
  instead of replacing it.
