# Every computer at once

rein connects to all your computers at the same time and lists their threads in one inbox
(ADR-115). There is nothing to switch.

## What is connected

- **Desktop app:** this computer's own daemon (or your chosen WSL distribution when **Use WSL
  only** is on; see [wsl.md](wsl.md)), plus every enabled computer on your rein-connect account and
  each installed WSL distribution directly over loopback.
- **Phone and web app:** every enabled computer on your account, plus a computer paired directly
  over your LAN or Tailscale, if you have one.

A computer is left out when its host is switched off under Settings → Hosts (that applies to
every device on the account), when you removed it on this device, or when this device is not
paired with it yet (Settings → Hosts shows how to pair). Switching a computer off only disconnects
it: its saved threads, and what you wrote for it and did not send, stay on each device and are
there when it is back on (ADR-321). The desktop never reaches its own daemon
a second time through the relay.

## Whose daemon it is

rein's daemon listens on this computer's port 47800. Another account on the same computer (fast
user switching, a shared workstation) or a `reind` you started inside WSL can hold that port
first. The app uses a daemon, and gives it this computer's access token, only after checking that
it is yours: the daemon holds a lock on your rein data folder and names its port there. It checks
again before every connection. When someone else has the port, your daemon starts on another one
(47900 to 47999) and everything works as usual; `shell.log` says so. A daemon of your own on
another port, such as a service installed with `--bind`, is found the same way (ADR-261).

## When this computer's daemon stops

The desktop app runs this computer's daemon itself and watches it (ADR-220). If it crashes, runs
out of memory or is stopped from Activity Monitor or Task Manager, the app starts it again on its
own: at once the first time, then waiting longer (up to 10 seconds) while it keeps failing, and
never more than six times in five minutes. Quitting rein, or installing an update, stops it for
good. While agents are working on this computer, quitting asks first: **Keep running** puts the
window where closing it does, and pressing the quit shortcut again quits. A daemon that runs as a
service goes on without the app, so nothing is asked. If the daemon's data was saved by a newer version of rein (you reinstalled an older one),
starting it again cannot help: the app stops trying and says so until you install that version or
a newer one.

**A damaged history.** Threads are kept in one file, `events.db`, in the daemon's data folder
(`~/.local/share/rein` on Linux, `~/Library/Application Support/rein` on macOS, `%APPDATA%\rein` on
Windows, or `REIN_DATA_DIR`). If a disk fault damages it so that it cannot be read, rein stops
trying to start, says which file it is, and leaves it exactly as it is: it never repairs, moves or
replaces it. Restore the file from a backup, or move `events.db` and any `events.db-wal` and
`events.db-shm` beside it to another folder to start with no threads. `reind` exits with code 65
then (78 for data from a newer rein); the systemd service `reind service install` writes does not
restart after either.

**A conversation that could not be read.** When only some conversations are damaged, rein starts
without them, keeps them exactly as they are, and everything else works as usual (ADR-302). A quiet
line in the sidebar, and at the end of the phone's inbox, then says **1 conversation could not be read**.
It opens a list with each one's title, project, folder and last activity, why it could not be read,
and what waits with it: queued messages, scheduled runs, watched pull requests, threads that belong to it
and its worktree, as far as rein can still tell. With several computers connected, each has its own part
under its name. Two things can be done with each:

- **Export** saves what can be read as one JSON file, on a phone through the share sheet. It says how
  many rows could not be read, and the file lists their numbers under `unreadable_rows`. Closing the list or
  losing the connection ends an export, and no file is saved. The phone apps take files up to 50 MiB: a
  larger conversation is exported in rein on the computer itself.
- **Try again** reads the conversation once more, for example after the file was repaired. If that works,
  it is back in the thread list and can be read at once. One whose own work record is damaged stays on hold,
  also after a restart. Any other works normally after the next start of rein
  on that computer: until then nothing in it runs or is sent, and a line over its message box says so in
  the app that repaired it. **Open** in the list shows it, also a subagent's, which the thread list does not
  have. If it does not work, nothing changes.

The number follows a repair on any of your devices, and the conversation is in the thread list of all of
them then (ADR-325). With an older rein on that computer, other devices see it when they connect again.

rein also tries again by itself each time it starts. It never deletes such a conversation, and does not offer
to. Only this computer's own app and devices with full access to it see the line. Guests never do.

With `thread_recovery_counts` in the hello, each page gives its own
`omitted_count`. A subscription to threads with `watch_damaged_threads: true` receives
`damaged_thread_count_changed` with the current count, then the new count when any device
successfully retries a repair. Zero means no threads are still waiting for repair.

Agents the daemon runs get your login shell's `PATH`, language, certificate bundle
(`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, …) and `SSH_AUTH_SOCK`, read once from `$SHELL` when the
app starts, even when rein was opened from the Dock, Finder or a launcher. The shell's `PATH`
entries come first (unless your `PATH` already has them all, as in a terminal with a virtualenv)
and nothing already set is replaced. On macOS every app gets a default SSH agent socket from the
system; an agent your shell sets up (1Password, Secretive) takes its place. Whatever your profile
prints (a banner, a terminal title) and options such as `set -e` don't get in the way. The app keeps
the last answer in `login-env` in its data folder, readable by you only. When the shell is the
same, rein starts with that answer and refreshes it in the background (up to 20 seconds).
Without one it waits up to about five seconds, then retries a slow shell in the background.
AppImage mount paths are left out of the saved answer. Once the daemon is ready, rein compares
what it started with to the refreshed answer. A new fnm folder in the same position in `PATH`
can wait until the next start if both folders still exist. A new SSH agent can also wait while
the old socket exists. Other changes, including adding or removing fnm, changing its priority
or replacing a missing folder, restart the daemon once if it confirms it is idle.
Background agents, scheduled starts, workflow steps,
clones, imports and writes can keep it busy even without a turn, install or open terminal.
Older daemons that cannot confirm this keep running. The next start uses the new answer. A launchd
service (`reind service install`) reads the shell at start too, and waits for the second try. Set
`REIN_NO_SHELL_ENV=1` to turn it off.

The window opens at once and says that rein is starting until the daemon answers. On Linux,
registering the app's links runs separately so a stuck system helper cannot hold up the window.
After sleep, a gap of more than ten seconds beyond a one-second clock tick tells the main window
and each separate conversation window to check their connections, even without a network change.

If the window's page crashes, it reloads after a second; if it keeps crashing, it waits up to a
minute between reloads and shows a short note meanwhile.

No log rein writes grows without limit. The desktop app's own log (`shell.log` in its log folder)
is capped at 512 KB with one older file beside it. A daemon run as a macOS launch agent writes
`~/Library/Logs/rein/reind.log`, and one an SSH add started in the background (where no service
manager runs) writes `~/.rein/reind.log`; each is capped at 10 MB with `reind.log.1` and
`reind.log.2` beside it, and only output that bypasses the log, such as a crash before it opens,
goes to `reind.err.log`. A launch agent installed by an earlier release keeps its old, uncapped
`reind.log` until you run `reind service install` on that Mac once: updates, from the app or from
another rein over SSH, restart the agent as it is registered and never rewrite it. Run
`reind serve --log-file <path>` (or set `REIN_LOG_FILE`) to do the same anywhere; a systemd service
logs to the journal, which rotates on its own. The log is always a regular file readable only by
you: rein doesn't write through a link, and narrows an older file's permissions when it opens it.
When a file is held open by another program (an editor or a virus scanner on Windows), it is copied
aside and emptied instead of moved, and the older files are kept. When the launch agent's or the
background daemon's `reind.log` was left over 40 MB by an earlier release, it is emptied once when
the daemon starts; a log file you chose yourself is never emptied.

## One inbox

The sidebar, and the phone's inbox, show every connected computer's threads and projects
together (ADR-134). While more than one computer is connected, each row's second line starts with
the computer's face and name.
Open any thread and it is there: its computer's connection is already up and its list is already
loaded, so only that thread's messages are read, once. Settle, pin, snooze and wake work on any
row, whichever computer it is on, and so do Regenerate title, Move to project, Turn into project
and side chats. A reply you send goes to its thread's computer even if you open a thread on
another one before it is delivered, and a reply waiting for a computer that is out of reach waits
on that thread, never marked Not sent because another computer is in front. Notifications, the
unread count in the window title and the phone's Inbox badge count every computer.

**Projects across computers.** With "Group by project" on, a repository you have on two
computers is one folder: rein reads each project's git remote (`origin`, or its only remote) and
puts checkouts of the same repository together, wherever they are on disk. A folder with no
remote groups with the folder at the same place under home on another computer (`~/code/notes`
on both), unless different repositories are registered at that place, in which case it stays a
folder of its own. The folder's header names the computers it is on while more than one is connected, and
each thread in it names its own. Renaming or removing such a project does it on every computer
it is registered on. With "Group by project" off, the list shows every thread by itself and, under
the Active threads, a Projects section with each project that has no thread yet on any computer,
so a project you added is never missing. "No projects yet" shows only when no connected computer has a thread or a
project, and only after every one of them has answered with its threads and its projects. Each
computer's projects are read once each time it connects. A repository on a server with a port
other than the usual one (`git.example.com:8443`) is a different repository from the same path
on another port. The case of a repository's name counts on a self-hosted server
(`Team/API` and `team/api` are two projects) but not on GitHub, GitLab, Bitbucket or Codeberg,
which ignore it. On Windows the home folder matches with either slash and in any case.

**Acting on many threads at once.** A selection (`⌘`/`Ctrl`-click and `⇧`-click on the desktop,
Select on the phone) and the range action (press Settle and drag) can take in threads from several
computers (ADR-146). Each computer gets the requests for its own threads, one at a time in the
list's order, and the computers are asked side by side, so a slow or unreachable computer never
holds up another. Threads on a computer that refuses or cannot be reached keep their place, and one
notice says how many did not change on which computer, and why; the rest still get their one Undo.
rein sends one request per thread, the same ones a single thread's menu sends, so a computer
running an older rein needs no update for this.

Dragging folders to reorder them works across computers. Dragging threads to reorder them is off
while threads from more than one computer are listed. The row menu's **Move up** / **Move down**
still works on the computer in front's threads; another computer's threads can be pinned, but not
moved up or down yet.

## Each computer's state

The hosts menu at the bottom of the sidebar and Settings → Hosts show each computer's own
connection: how it is reached (Direct, Tailscale, Relay), its round trip, and whether it is
online. On a small map, a filled dot above a computer means connected and an open dot means
reachable. Larger groups appear in a column with each connection state beside the computer.
A dashed line means asleep or offline. Select a computer or WSL distribution to see its details beside the map
or, on a narrow screen, below it. You can expand the thread list and open a thread there.

Choosing a connected computer in the hosts menu makes it the one in use at once, with
nothing read again: the hosts menu marks it, new chats start on it and Add project adds to it. A
thread or a draft you have open on another computer stays open and keeps working on its own
computer; the computer you chose takes over the rest of the app (settings, the start screen) as
soon as you leave that thread or draft. Add project opened meanwhile shows the chosen computer's
folders, and the thread or draft you had open comes back when the dialog closes.

**Short of memory, disk or CPU.** Each computer also reports its own load. While one runs low on
memory or disk space or is overloaded, a notice at the bottom of the sidebar (a pill on the
phone) names it and the agents using the most, each with a Stop. See
[load-warnings.md](load-warnings.md).

**At launch.** Every computer the app kept connected last time is listed at once with the threads this
device saved from it, also without a network, and is dialed straight away. A computer that has since
left the account, been switched off or been removed here goes as soon as rein-connect says so. When the
network comes back the list is read again at once.

**Asleep.** Each computer keeps a record of when it is running. One that is usually off for part
of the day (a laptop that sleeps) says so, and while another of your computers is up it reads
**asleep** instead of offline. Nothing warns about it, and the app never waits for it: if it is
the computer you used last and another one answers first, the app opens on the one that answers.
It takes two days of running for a computer to know which kind it is.

**Space of the thread history.** rein removes what newer rows replaced from the history as it goes,
and a history file made by this version gives that space back to the disk a little at a time. An
older file only reuses it. When at least 512 MB and a quarter of the file are unused, Settings →
Threads shows **Storage** with **Reclaim space** for that computer. It rebuilds the file without the
unused part and deletes nothing. New messages wait until it is done, so rein refuses while an agent
works; your threads stay readable on every device meanwhile. It needs free disk space for about two
copies of what the file holds.

**Awake while agents work.** A computer does not go to sleep on its own while an agent works on it:
a turn runs, an agent it started in the background works, or a watched pull request has CI queued
or running. Expected checks, reviews and approval waits do not keep it awake. After four minutes
without a change in running or queued jobs, a build stops counting. Even with progress it counts
for at most five minutes on battery or an unknown power source and thirty minutes when plugged in
(ADR-312). The computer may sleep again a minute after the last one stops, and while agents only wait for your answer, for a usage limit to reset or for a
scheduled time. The screen still turns off and locks. Closing a laptop's lid still puts it to
sleep. The switch is Settings → Threads → Sleep, on by default and separate for each computer
(ADR-262). On Linux rein asks systemd-logind, so choosing Suspend yourself while an agent works may
ask you to confirm, and a rein started outside your desktop session (over SSH, on a server) is
usually refused; the log says so once. Inside WSL rein cannot keep Windows awake: use Windows'
power settings.

**A damaged file.** If a power cut or an edit leaves one of rein's own lists unreadable (projects,
forge or Linear accounts, ACP agents, outside agents, project approvals, text generators, paired
devices, the Connect sign-in, and in the desktop app the WSL and SSH computers), rein starts without
that list and keeps the damaged file beside it as `<name>.corrupt-<time>.json`. The log names it. A
list that a newer rein wrote and an older one doesn't understand waits as `<name>.unread.json`, and the
next rein that can read it takes it back, unless you saved a new list or signed out meanwhile. If the
paired-device list can't be read at all (its permissions, a failing disk), rein leaves it alone and
accepts no new device until you fix that and restart rein.

**Its own clock.** Each computer says what its clock reads when the app connects, and the app
compares that computer's times on it: a thread's age in the sidebar, and whether a message you
sent is still about to start its turn (the computer refuses a snooze until it does). A computer
whose clock is a few minutes off, such as a WSL or VM clock after its host slept, is not misread.
When its clock catches up, the next turn it starts corrects the app. An older daemon doesn't say,
and the app compares on this device's clock.

When the relay is the only route and says the computer is offline, rein waits for its online
signal and retries immediately when it arrives. It also tries every three minutes in case the
signal was missed. Opening the computer or returning to the app can retry sooner. A computer
with a direct LAN or Tailscale route keeps trying that route even while the relay says offline.

## Settings for each computer

Settings pages that belong to your computers start with **Settings for [All computers ▾]**, as in
T3 Code (ADR-159). Under **All computers**, the default:

- A setting every computer has (auto-settle, auto-resume, the worktree branch prefix, the
  submodule default, memory budgets, which harnesses get rein's tools, the preview tunnel) is
  saved on every connected computer at once, so they stay the same. One your computers disagree
  on reads **Mixed** until you change it.
- What each computer keeps for itself (its harnesses and agents, projects, scheduled tasks,
  secrets, forge accounts, CLIProxyAPI profiles, text generators, who writes its thread titles and
  commit messages, worktrees, outside agents) is
  listed in one section per computer, under its face and name, and each section changes only that
  computer. A path (where worktrees or clones go) or a secret is only ever saved on its own
  computer.
- A computer that is not connected keeps its own values and is named under the menu.

Choose one computer in the menu to see and change only its settings; the rest of the app keeps
using the computer it was using. If that computer disconnects, what you had open stays, with
anything you typed, and the page reads its settings again when it is back; after 10 s the page
says it can't be reached. Nothing is saved until then, and never on another computer. A computer that refuses a change is named, and the others keep
it. The menu goes back to All computers when you leave Settings.

A save never waits long on one computer. One that is asleep (often offline and not connected) is
named as not reached at once. One that is reconnecting gets three seconds to come back, and so
does one whose connection drops while the save reads its current value; past that it is named as
not reached and nothing is written to it.

## Adding a computer over SSH

In the desktop app, open **Settings → Hosts → Add host → Over SSH**. Enter the server's IP
address or hostname and your username. You can also paste `user@host` or enter an SSH alias
and leave the username blank. For a custom port, enter an address like `192.0.2.10:2222`.
Select **Test connection** to check the server first or **Add computer** to install and connect.
This option is available on desktop only.

The server field suggests the hosts of your `~/.ssh/config` as you type, and the arrow in it lists them
all. rein only reads that file and the files it `Include`s: it runs nothing and connects nowhere until
you choose. Patterns such as `Host *.lan`, and computers you already added, are left out. A host in a
file included inside a `Host` block is suggested only if that block matches it, as in `ssh`. A host inside
an `Include` under a `Match` other than `Match all` is not suggested either, since only `ssh` can tell
whether it applies. You can type any other host as before.

- **SSH key (recommended).** rein uses your system SSH client, configuration and agent. Keep
  your private key on this computer and put the public key on the server. If you have a key
  pair and the server accepts passwords, you can run `ssh-copy-id user@host` where available.
  Load a passphrase-protected key into your SSH agent. rein never forwards the agent.
- **Password.** Choose **Password** and enter the server account's password. The server must
  allow SSH password authentication. rein holds the password in memory for this connection
  so the tunnel can reconnect after sleep. It forgets the password when you quit, remove the
  computer or the server rejects it. After a restart, rein tries your keys first. If you need
  to sign in again, open **Settings → Hosts → Over SSH** and choose **Use a password**.
  You can switch to a key by installing your public key and choosing **Try SSH key again**.
- **Two-factor authentication.** Turn on `ControlMaster` in `~/.ssh/config` and open an SSH
  session to the computer in a terminal first. Choose **SSH key** to reuse that connection.
  Removing the computer stops rein from using it and leaves your terminal session open.
  Windows' built-in OpenSSH can't share a connection this way, so from a Windows desktop a
  computer that asks for a code each time can't be added over SSH: use a key the computer accepts
  without a code (with `ssh-agent` holding its passphrase), or pair it another way under **Add
  host** (sign it in to your account, or a pairing code).
- **Host keys.** The first time, rein shows the computer's key fingerprint and the command that
  prints it on the computer (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`, or the `rsa` or
  `ecdsa` file for those key types). Compare them before you choose **Trust and continue**. rein
  keeps keys you trusted in its own file and never adds one by itself; your own `known_hosts` is
  read exactly as your config says. A key that changed is refused: if you reinstalled the
  computer, remove its old key from your `known_hosts`.
- **Test connection** checks that SSH signs in, that the computer runs Linux (x86_64, or ARM64
  with glibc 2.35 or newer) or macOS, and which of `claude`, `codex` and `opencode` its login
  shell finds. On Linux with systemd it also says whether rein keeps running while you're signed
  out: if not, rein stops when the tunnel closes (this computer sleeps or quits), along with any
  agent running there. Run `loginctl enable-linger` on that computer to keep it running. A harness rein runs
  there must be on the login shell's `PATH`; check with
  `ssh user@host "sh -lc 'command -v claude codex opencode'"`.
- **Installing rein there.** If the computer already has reind as new as the newest release (or
  newer), rein keeps it. A reind older than 2.7.0 can't pair over SSH: rein installs a newer one,
  or, when it can't download one, asks you to update reind on that computer. If an older reind
  is running there, rein replaces and restarts it only while no turn is running there, as
  `reind update` does; if one is (or reind doesn't say), rein leaves it as it is and asks you to
  add the computer again when the turn has finished. reind on that computer checks this itself,
  again right before it restarts, and finds a service you set up on another port or data folder.
  It restarts that service as you set it up, never rewriting it: its port, data folder and
  anything else you set stay as they were (when the service runs reind from another path, the
  new reind is put there too). Otherwise this app downloads the release,
  checks its signature exactly as `reind update` does, copies it to `~/.rein/bin` and checks it
  again there. Each add copies it under a name of its own, so two desktops adding the same
  computer at once never spoil each other's copy. A copy that fails is deleted when the computer
  can still be reached. One left behind by an add that stopped half-way (the app quit, the link
  dropped) is deleted by the next add to that computer once it is a day old; until then it stays
  in `~/.rein/bin`. rein only deletes its own copies there (`reind.part.*` and `reind.staged.*`
  with rein's 16-character names), never a file of yours. It never
  installs a binary that isn't signed, so a development build of the app can only add computers
  that already have reind. reind then runs as your user's service (or in the background where
  there is no service manager), or the one already running is used.
- **The tunnel.** rein pairs over an SSH tunnel to the computer's own loopback port, which this
  app keeps open while it runs: network access on that computer stays off, the pairing works only
  through that tunnel (never over its LAN listener, if that is on), and the tunnel listens on
  `127.0.0.1` here only. **Add computer** says the computer is added only once this app has paired with
  it; if the computer refuses, it says so and nothing is left half-added. After sleep or a network change it reconnects by itself; **Reconnect**
  in Settings → Hosts → Over SSH dials at once. The computer is then connected like any other, with
  its threads in the one inbox.
- **Slow and lost links.** A computer about a second of round trip away (satellite, tethering
  abroad, a far server behind a jump host) still connects: SSH gets up to a minute to sign in and
  open the tunnel, and only then does reind have 20 seconds to answer through it, with each check
  given a few seconds. When this computer wakes from sleep, rein checks each tunnel within a few
  seconds, even one that still shows as connected. A tunnel that still answers is kept; it is
  checked twice, with time to match how fast it answered before, and replaced only if neither
  check gets an answer, or at once if nothing listens on it any more. So after waking on another
  network, a tunnel that no longer works can still show as connected for up to about 40 seconds
  (10 seconds on a quick link) before rein dials it again. Every SSH call rein makes sends
  keep-alives, so when the link goes quiet (this computer sleeps or changes network) an install
  or a pairing fails in about a minute instead of waiting out its whole time limit. A call that
  goes through your own shared `ControlMaster` connection uses that connection's keep-alives
  instead, as your config sets them; without any, an install through it can still wait out its
  10 minutes. A call that runs out of time or fails to connect, or a tunnel that is closed, ends
  together with anything SSH started for it, such as a `ProxyCommand` helper (`cloudflared`,
  `aws ssm`). On Windows, rein runs each `ssh` in a job object that ends with it.
- **Pair again** shows when the computer refused this app (you revoked it there, or the first
  pairing didn't finish); the row says so instead of "Connecting". It pairs with a new key and
  then revokes the one it replaced on that computer. If a different rein answers there now
  (its data folder was reset, or another rein service took the port), Pair again says so and
  changes nothing: remove the computer, then add it again. This app uses keys of its own for each
  computer added over SSH, so **Remove** revokes every key it paired with that computer there
  (another alias of the same computer stays paired), closes the tunnel and forgets it here, its
  saved threads included; rein stays installed there. A computer that is also signed in to your
  account shows and connects once, as the one added over SSH. Settings → Hosts → This computer
  is always about the desktop you're on, even while a computer added over SSH is in front. If the computer can't be reached, remove this app from its paired
  devices under Settings → Hosts → This computer on that computer. This app remembers every key
  it paired there until that computer confirms the revoke, so adding it again later revokes any
  key a Remove couldn't. If your keychain is locked or won't let rein read a key, **Remove** and
  **Pair again** stop and change nothing: unlock it and try again.
- **This computer** shows only once rein has checked that the connection is to the desktop
  you're on. It never shows for a computer you paired on your network or one added over SSH. If
  you reset rein's data folder while the app runs, it shows again once rein reconnects.
- **Demo mode** starts no SSH tunnel: computers you added over SSH stay closed until you leave the
  demo.

## Naming a computer

A computer goes by its host name until you name it (ADR-141). To rename it, choose it in
**Settings → Hosts** and use the pencil beside its name, **Rename …** in the hosts menu (for the computer in use), or its row
in Settings → Devices, or run this on the computer itself:

```sh
reind name               # print the name
reind name "Big box"     # rename it (at most 64 characters, 40 in Chinese or Japanese, one line)
reind name --reset       # use the host name again
```

`reind name` works whether or not rein is running; a running computer picks the name up within
two seconds. Every device shows the new name at once: the sidebar's folder headers and row chips,
the hosts menu and Settings. Press **Enter** or use the save button. In both the dialog and
Settings → Devices, clearing the field or entering only spaces restores the host name. If saving
fails, rein shows the error and puts the previous name back in the field.

The computer keeps its name. While this device is connected to it, a rename goes to the computer,
which tells your other devices and rein-connect. Refreshing the list while rein-connect catches
up keeps the name the connected computer gave you. A computer that is out of reach is renamed on
rein-connect, and takes the name the next time it connects. If it was also renamed on the computer
itself meanwhile (with `reind name`), the computer's name wins, and signing the computer in again
never undoes either. A computer running an older rein can still be renamed through rein-connect,
for your other devices; update it so it keeps the name and can be renamed from there too. A name
given to a computer's row in Settings → Devices before this existed becomes the computer's name
once rein-connect is updated. Only the computer itself, an app signed in to your account, or a
device paired with the **admin** permission can rename a computer. Two computers that start with
the same name, such as two PCs whose WSL distributions are both "Ubuntu", stay two computers on
your account. Renaming a computer never moves its threads, projects or shared MCP servers: those
belong to its host, which keeps its host name underneath.

## Removing a computer

In **Settings → Hosts & devices**, select the computer on the map.

- **Remove from account** works even when the computer is offline, disabled, or missing from
  the device list. Confirm the computer’s name to remove it from the account on every device.
  This signs out the computer and its linked desktop app and removes its pairings. Files and
  threads on the computer stay there. To add it again, sign in on that computer.
- **Remove from this device** stops connecting here and forgets the threads this device saved
  from the computer. It stays on your account and on your other devices. This device skips
  the computer in **Update all**. Choose **Add back** to reconnect. Signing out forgets the list.
- To pause access on every device and keep the computer on the account, turn off **Enabled**.

If a reinstall leaves two entries, select the old one and choose **Remove from account**.

## New threads

The new-thread chooser lists every connected computer's projects; while more than one is
connected, each row names its computer, and the one you pick is where the thread starts.

**New thread** in a project folder starts on the computer you last started a thread on for that
project while it is online, else on the only one of its computers that is online, else on the one
already in use, else on the one used most recently. A draft is always for one computer: its
folder and its host are that computer's, and opening it brings that computer forward. The draft has a **Computer** choice while
more than one computer is connected: it lists the project's computers (every computer for a
chat). Choosing another moves the draft there at once, into that computer's folder of the same
project, and brings what you typed along when nothing is waiting there. A draft only moves this
way: it never follows another computer to the front. The computer you last pressed **Start** on
is remembered for its project on this device, however you opened the draft. **Start** sends the
thread to the computer the draft is for; if the draft moved to another computer or folder after
you pressed it, nothing is sent and a message asks you to check where it starts.

### Choosing the computer by free memory and CPU

Settings → Threads → **Computer for new threads** can choose instead. It is off at first, and each
device keeps its own setting. With **Choose the computer automatically** on, **New thread** in a
project folder starts on the project's online computer with the most room:

- Room is the scarcer of free memory and free CPU, in absolute amounts: a large computer half in
  use can still have more than a small idle one.
- A computer with a load warning ([load-warnings.md](load-warnings.md)) comes after those without
  one, and one that is nearly out comes last.
- When two are close, the computer the project would start on anyway is kept, so a project does not
  move back and forth.

Each computer has a choice of its own: **Prefer** picks it first while it has no warning,
**Automatic** lets room decide, and **Only when I choose it** never picks it for you. If every
online computer is set to that, the project starts where it did before.

The app asks each connected computer every 20 seconds, only while the setting is on, at least two
computers are online and the app is on screen. An answer more than a minute old is not used. A
computer whose load is not known (an older rein, or no answer) comes after every healthy one that
is known; when none is known, the choice is the usual one above. An offline computer is never
chosen.

The choice is made once, as the draft opens. An open draft never moves by itself, and what you pick
in its **Computer** menu stays. While the setting is on, that menu also shows each computer's room
and has **Most free computer**, which chooses again. The new-thread chooser is not affected: there
you pick a project on a computer.

What a computer answers is its total and free memory, its cores and how busy they are, and its
warning levels. It names no process, agent, thread or folder.

A new chat starts on the computer you last chose (in the hosts menu, by opening a draft on it, in
a draft's **Computer** choice, or by pressing **Start** on the start screen's own draft, whose
computer nobody chose) while it is online, else on this computer, else on one of your computers
that is online. Only those choices change it, at the moment you make them; a thread's start
answering later never does. **Add project** shows which computer it adds to and lets you
choose another while more than one is connected. From the moment you add, create, clone or
import until that work ends, the dialog shows only that work, on that computer: the other ways
to add a project and the computer choice come back when it is done (a failed clone first offers
**Close** and **Try again**). Closing the dialog or **Continue in background** lets the work
finish by itself: a message says when it is done, and the next Add project starts empty.
Whatever an earlier opening of the dialog sent answers there, never in a later one. If the
computer loses its connection while the work runs, the dialog says so and lets you choose
another computer. Choosing one moves the dialog to that computer's ordinary form; the work goes
on in a message, like after **Continue in background**, also if you come back to the first
computer before it ends. When the first computer reconnects, rein asks it how the work went and
says so once (or forgets work its restarted daemon no longer has). This holds also when the
connection dropped right after you pressed **Clone** or **Import**, before the computer answered:
the dialog keeps showing the work, and once the computer is back rein takes up the clone or
import that came from that very start: each start carries an id of its own, which the computer
keeps with the work and reports back. Another device's clone (even of a repository with the same
name) or import is never taken for yours. If the computer reports nothing of that start, or it
runs an older rein that reports no ids, a message says rein couldn't confirm the work started;
whatever it added still appears in the sidebar. A refusal from the computer still shows at once. Work the dialog no longer
shows always ends in a message, whatever else is on screen. The dialog is one for the whole app,
so resizing the window across the phone width keeps it, and its work, as it was. When you chose **Add
project…** in the new-thread chooser, the draft that follows opens on the computer the project
was added on, whichever computer was in front before; so does **Start a thread** on a finished
clone's toast. A clone or an import stays with the computer it was started on: its progress, the
projects it adds and its message name that computer, also when it finishes while another one is
in front. A computer you remove takes its clones with it.

## Cost

Each computer's project list is read once per connection (each time it connects or reconnects);
bringing a computer forward reads nothing. A list is asked again when this device adds, clones or
imports a project while an earlier list is still on its way, so the late answer never hides it.

Computers in the background check their connection once a minute instead of every 10 seconds, so
each one costs a sixth of the idle traffic of the computer in front. Each computer sends this
device the live text of only the threads you have open on it, so one you are not reading sends
just each turn's start and end and its thread list changes, never the words. A quick reconnect to
a computer that has not restarted keeps its thread list instead of reading it again. When the list
is read again, threads that did not change keep what is on screen, so nothing redraws, and a thread
that changed while the list was on its way keeps its newer state.

Connecting and reconnecting to a computer pipelines `Hello`, `Subscribe`, and cold-start
`ListThreads` into a single round trip on top of the 1-RTT plain `Noise_IK` handshake (using
`x-rein-handshake` on native dials and `/secure?hs=<hex>` on browser/WASM dials), and desktop cold
start binds the local daemon without waiting for slow harness `--version` probes (showing the
loading state via `harnesses_detecting` until background probes finish) while signalling readiness
directly over the desktop control channel
([ADR-178](decisions.md#adr-178-one-rtt-plain-ik-openwelcome-upgrade-handshake-piggyback-pipelined-bootstrap-and-non-blocking-daemon-startup)).
