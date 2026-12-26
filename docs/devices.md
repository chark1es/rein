# Devices

Watch and drive the Android emulators, Android phones and iOS Simulators of a thread's computer
from the thread's **Device** tab, on the desktop, the phone or the hosted web app, the devices of
other computers it reaches over SSH, Expo's cloud simulators, and the devices of a Simlock pool. Agents rein runs on that computer can use them too. The
design is ADR-153 in [decisions.md](decisions.md).

## Turn it on

Devices is a Labs feature, off by default, and set per computer: open **Settings → Labs** with that
computer in front and turn on **Simulators, emulators and Android phones**. A device with admin
access can change it. While it is off, rein runs none of the device tools and the Device tab is
not shown. The switches answer at once, even while a device tool is slow, and turning one off
stops anything still waiting to run.

## What the computer needs

| To use | Install on the computer |
| --- | --- |
| Android emulators and phones | Android SDK Platform-Tools (`adb`), on `PATH` or under `ANDROID_HOME` / `ANDROID_SDK_ROOT` / the usual SDK folder (in WSL, the Windows SDK's `adb.exe` works too) |
| Starting an emulator from rein | The Android Emulator (Android Studio's SDK Manager) and a virtual device (Device Manager) |
| iOS Simulators | A Mac with Xcode |
| Tapping and typing in an iOS Simulator | `serve-sim` on that Mac: `npm install -g serve-sim` |
| The command agents get for a device they open | `agent-device` on the device's computer: `npm install -g agent-device` |

rein installs none of these itself. The two npm tools need Node.js, on a `PATH` rein can see.

rein looks for the tools again each time it lists devices, so there is nothing to restart after
installing one. The Device tab says which tools it found and what to install.

A phone needs **USB debugging** on. The first time, the phone asks to trust the computer; until you
allow it, the tab says it is waiting. A phone paired over Wi-Fi with `adb pair` and `adb connect`
shows up like a plugged-in one.

## The Device tab

- Pick a device from the menu at the top left. Running devices come first. The tab stays on the
  device you picked: an emulator you start keeps its place, another emulator that later starts on
  the same `emulator-5554` serial is not mistaken for it, and if a device goes away the tab asks you
  to pick another rather than switching on its own.
- **Start** starts an emulator (an AVD) or boots a Simulator; **Stop** shuts it down. A phone
  cannot be turned off from rein.
- Click the screen to tap, drag to swipe, and hold to long-press. While the screen has focus, what
  you type goes to the focused field on the device; Enter and Backspace work, and pasting sends the
  text. Android types plain ASCII this way only.
- The tool bar has **Back**, **Home**, **Recent apps** and, for emulators, **Rotate** (portrait and
  landscape). rein does not rotate a phone, because that turns off its auto-rotate.
- On the phone the tab is in the panel sheet: view, tap and swipe.
- An iOS Simulator takes taps, swipes, text, Enter, **Home** and **Rotate** through `serve-sim`. It
  has no Back or Recent apps, and `serve-sim` has no Backspace. Without `serve-sim` it is view-only.
- When an agent opens a device for the thread you are looking at, the tab comes up and shows it. When
  the agent closes it, the tab says so and waits for you to pick one. What you pick yourself stays
  until the agent opens another.
- Watching a screen needs the same access as driving it, since a screen can show your own phone:
  a device paired without terminal access sees the list of devices but no screen.

The screen arrives as still images, up to four a second, only while the tab is open and the window
can be seen. Nothing is sent while the screen does not change, and a slow connection skips to the
newest image instead of falling behind. Closing the tab, or hiding the window, stops the stream; the
device keeps running. Taps and typing reach the device one at a time, in the order you made them.
Each is for the device as it was when you made it: if that cloud session or lease ended before its
turn, or a new listing shows another emulator on the serial, it is refused and never goes to the next.
If the connection drops, the last image stays, dimmed, and taps and typing are ignored until the
screen is live again, so nothing lands on a screen you can no longer see.

An emulator's serial (`emulator-5554`) can pass to another emulator while you are away. So after
the window was hidden, the tab was closed, the connection dropped or you switched computers, rein
lists the devices again before it shows that emulator's screen or lets its keys, Rotate or Stop
act. Until then they are greyed out; if that listing fails, they stay that way until one succeeds.
A phone plugged in by cable keeps its keys through a reconnect.

If `adb`, the emulator or `xcrun simctl` fails or times out for a moment (adb's server restarting,
`simctl` while Xcode boots a Simulator), the list keeps what that tool found last, with its error,
and taps and typing on a running device keep working. An emulator's serial is its console port,
which the next emulator to start can take, so until `adb` lists again rein asks a kept emulator
which AVD it runs before it stops it, shows its screen or sends it input, and refuses if the answer
changed or none comes. A device you stopped is not listed as running again, and a listing that works
and no longer names a device removes it. A tool that is uninstalled, or Devices turned off, forgets
what that tool listed.

The first tap or key in a Simulator starts a `serve-sim` server for it, which listens on that Mac's
loopback address only. It stops when Devices is turned off or the Simulator shuts down. One that was
already running is used and left alone. If rein itself exits, a server it started keeps running until
the Simulator stops or you run `serve-sim --kill`.

## Device hosts

A **device host** is a Mac or Linux computer this one reaches over SSH, such as a Mac mini that runs
the Simulators for a thread on a Linux server. With admin access, add it under **Settings → Labs →
Device hosts** as `user@host`, `user@host:port` or an alias from the SSH config of the account rein
runs as. Its devices then appear in the same list, with the host's name.

- `ssh` must connect without asking anything: sign in with a key, and connect once from a terminal
  so the host key is known. rein never stores a password, never accepts a new host key, and forwards
  no agent and no ports.
- rein runs the same tools there that it runs here, and installs nothing. It looks for them on the
  `PATH` of a non-interactive SSH session, in the usual SDK folders and in `/opt/homebrew/bin`,
  `/usr/local/bin`, `~/.local/bin`, `~/.bun/bin` and `~/.volta/bin`. Node.js from nvm is not found
  there.
- A host that is slow or down does not hold up the list: this computer's devices still show, and rein
  tries the host again about every 30 seconds.
- An emulator started on a host has no window there. It keeps running when the connection ends.
- Each still is one more trip over the network, so a host's screen moves more slowly.
- Removing a host, or changing its address, ends its screens. Its devices keep running.

The list of hosts is in `device-tools.json` in the data folder. Only a connection with admin access
sees their addresses.

## Cloud devices and pools

With admin access, add these under **Settings → Labs → Cloud devices and pools**. Each needs an access
token of its own. rein keeps it in the OS keychain, or in its encrypted secret file, never shows it
again, and sends it only to the address it was saved for. The rest is in `device-providers.json` in the
data folder. rein talks to both services itself, so the computer needs no `eas` or `simlock` command.

Their devices are in the Device tab's list with the name you gave. Pick one and choose **Start**. Each
one ends after the minutes you set, and **Stop** also cancels one that is still starting. Turning
**Devices** off, or removing the provider, ends them all. An Expo provider is removed only once Expo has
confirmed that its sessions ended (see below).

### Expo Simulators

[Expo Simulators](https://docs.expo.dev/eas/simulators/introduction) run an iOS Simulator or Android
Emulator in Expo's cloud. **Expo bills every session to your account until it stops.**

1. Your Expo account needs a paid plan (`eas simulator:availability` tells you).
2. Create an [access token](https://docs.expo.dev/accounts/programmatic-access), best for a robot user
   with the **Runner** role on the account that owns the project.
3. Choose **Add → Expo Simulators** and enter the token and the project ID (`extra.eas.projectId` in your
   app config).
4. Set the limits. **Stop after** is 115 minutes at most, which is Expo's own limit. Watching doesn't
   count as use, so a session you only watch stops at the idle limit.

Starting one asks first, with those limits; rein doesn't know your plan's price. If someone raises the
limit while the question is open, you are asked again. An agent can use a session you started. It can
start one itself only if you turn on **Agents may start sessions without asking**.

- Closing the tab, or `device_close` without `shutdown`, does not stop a session.
- rein writes down each session before it asks Expo for it. After a restart it goes on with the ones that
  run. If you already asked rein to stop one, it keeps trying after a restart. One whose start got
  no clear answer is looked for by name and stopped. A session counts against
  your limit until Expo confirms it ended.
- Removing the provider while a session has not ended stops the session and says so, and the provider
  stays, with its token: rein needs both to go on stopping it, also after a restart. Remove it again once
  the session is gone from the list.
- Keep the saved token until all sessions end. To replace a revoked token sooner, wait for Expo to
  reject it on two checks at least one polling interval apart for **each** remaining session. A
  successful check resets that session's count. If Expo lets rein read a session but refuses to
  stop it, the stop result takes priority. A restart clears these counts.
- If a check is in progress or the token was just refused, try saving the replacement again in
  about a minute. Rein uses the new token to continue any pending stops.
- If the token stops working, or rein can't reach Expo, a session runs on until its own limits. You can
  stop it on expo.dev. The provider can be removed once a working token lets rein see that it ended.
- An Expo emulator's screen comes from Expo's screenshot route, and **Expo keeps each screenshot with the
  session for 30 days**, where anyone who can see the project can open it. So rein takes one after each
  input, another a second later, and otherwise one every ten seconds while you watch. An iOS Simulator's
  screen is streamed and leaves nothing behind.
- An app on your own computer, such as Metro, is not reachable from a session unless it has a public
  address.

### Simlock

[Simlock](https://incubator.callstack.com/simlock/) shares simulators and emulators from Macs and Linux
computers you run. rein leases one, renews the lease while it holds it, and gives it back; Simlock then
deletes it, with everything on it.

1. On the worker or gateway, make a token for this computer: `simlock token create --role agent --label
   rein` (with `--gateway` for a gateway).
2. Choose **Add → Simlock pool** and enter the token and the address. It has to use https, for example
   through Tailscale Serve, unless the pool runs on this computer.

- An agent token can run commands on the pool's computers, so rein never gives it to an agent. The
  command an agent gets has a *handover* instead: a secret for that one lease, which ends with it.
- Only one thread at a time gets a Simlock lease's command. Other threads can view the screen and
  send input. Close the device in the first thread before requesting the command in another one.
  When a lease ends, its commands stop working. Open the replacement device again to use it.
- A token holds one device at a time unless the pool's `lease.maxPerRequester` is higher.
- Tapping and typing in an iOS Simulator needs `capabilities.input.enabled` on the worker, and on the
  gateway if there is one. Rotating it, and everything on Android, works without that.
- On a worker with `ios.sandbox.enabled`, Simlock refuses the command rein takes an iOS screen with, so
  there is no screen.
- If rein stops, its leases end within five minutes. They are not taken up again after a restart.
- Enrolled phones are not offered.

## Agents

Turn on **Agents can use devices** in the same Labs group, and the agents rein runs on that
computer get seven tools from rein:

| Tool | What it does |
| --- | --- |
| `device_list` | Lists the devices of this computer and its device hosts, their ids and states |
| `device_open` | Starts a device if it is off, shows it in the thread's Device tab and returns a command for it |
| `device_close` | Takes it off the tab and ends the command; with `shutdown` also turns an emulator or Simulator off |
| `device_start` | Starts an emulator or Simulator, waits until it has booted (up to three minutes) and returns the id it runs under |
| `device_screenshot` | Returns the screen as an image and its size |
| `device_tap` | Taps at a position in the newest screenshot's pixels |
| `device_swipe` | Drags between two positions (scrolls) |
| `device_type` | Types text into the focused field, optionally pressing Enter |
| `device_press` | Presses Back, Home, Recent apps, Enter or Backspace |

A device on a device host has its host in its id (`mac-mini/A1B2…`), so every tool can target it. An
agent cannot add a host, closes only what its own thread opened, and cannot turn off a phone or a
device another thread has open. A device that takes long to start makes `device_open` answer "still
starting"; the agent calls it again.

**The device command.** `device_open` returns a command that runs `agent-device` bound to that device
and that thread: `open <app>`, `open <app> <deep link>`, `snapshot -i`, `press`, `fill`, `alert`,
`settings`, `logs`, `record`, `install` and more (`help <command>` explains each). rein adds the
device and a session of the thread's own to every call. It refuses a call that names another device,
session or daemon, and the commands that manage those. For an emulator it first checks that the
serial still runs the same virtual device. An emulator that does not say which virtual device it runs
when it is opened gets no command, and `shutdown` leaves it on, since another one could have its serial
by then; opening it again asks once more. The command stops working when the device is closed, when
**Agents can use devices** or **Devices** goes off (a call under way ends too) and when rein restarts.
For a cloud or pool device the command runs on this computer, which needs `agent-device` (0.21.40 or
later for Simlock), and `close` is refused for a pool's device because it would give the device back.
On a device host the command runs there, so a path in it, such as where `screenshot` saves, is a path
on that computer. `agent-device` keeps its state for rein apart from yours, in `device/agent-device`
in the data folder, or `~/.rein/device/agent-device` on a host.

The harness's rein-tools switch in **Settings → MCP
servers** turns these off with the rest of rein's tools.

## Not yet

Video streaming, a pool's enrolled phones, and buttons for dark mode, location and permissions are not
in rein yet. A Windows computer cannot be a device host.
