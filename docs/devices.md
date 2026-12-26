# Devices

Watch and drive the Android emulators, Android phones and iOS Simulators of a thread's computer
from the thread's **Device** tab, on the desktop, the phone or the hosted web app. Agents rein runs
on that computer can use them too. The design is ADR-153 in [decisions.md](decisions.md).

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
- iOS Simulators are view-only for now: use the Simulator app on that Mac to tap and type.
- Watching a screen needs the same access as driving it, since a screen can show your own phone:
  a device paired without terminal access sees the list of devices but no screen.

The screen arrives as still images, up to four a second, only while the tab is open and the window
can be seen. Nothing is sent while the screen does not change, and a slow connection skips to the
newest image instead of falling behind. Closing the tab, or hiding the window, stops the stream; the
device keeps running. Taps and typing reach the device one at a time, in the order you made them.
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

## Agents

Turn on **Agents can use devices** in the same Labs group, and the agents rein runs on that
computer get seven tools from rein:

| Tool | What it does |
| --- | --- |
| `device_list` | Lists the devices, their ids and states |
| `device_start` | Starts an emulator or Simulator, waits until it has booted (up to three minutes) and returns the id it runs under |
| `device_screenshot` | Returns the screen as an image and its size |
| `device_tap` | Taps at a position in the newest screenshot's pixels |
| `device_swipe` | Drags between two positions (scrolls) |
| `device_type` | Types text into the focused field, optionally pressing Enter |
| `device_press` | Presses Back, Home, Recent apps, Enter or Backspace |

An agent only reaches the devices of the computer its thread runs on. Input works on Android; an
iOS Simulator can be listed and looked at. The harness's rein-tools switch in **Settings → MCP
servers** turns these off with the rest of rein's tools.

## Not yet

SSH device hosts, device pools, video streaming, iOS input and the extra tools (dark mode,
location, permissions) are not in rein yet.
