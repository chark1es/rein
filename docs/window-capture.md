# Window capture

Capture another app's window and attach it to your draft, so the agent can see what you are
looking at: a browser page, an error dialog, a terminal, a design. The picture carries the app's
name and the window's title, and, if you ask for it, the text the app shares with accessibility
tools. It is the desktop app's feature (macOS, Windows and Wayland Linux) and is off until you
turn it on. T3 Code calls the same thing SnapShots.

## Turning it on

Open **Settings → Window capture** in the rein desktop app and turn on **Capture windows**.

- **Shortcut.** The default is `⌘⇧⌥C` on a Mac and `Ctrl+Shift+Alt+C` elsewhere. Click it and
  press a new chord to change it. A capture shortcut is Cmd/Ctrl plus Shift or Alt (or both) and
  a letter, digit or F1–F12: Cmd/Ctrl with one key belongs to apps, a bare key would fire while
  you type, and macOS keeps `⌘⇧3`–`⌘⇧6` for its own screenshots. A chord one of rein's own
  commands uses is refused too, because a global shortcut takes the keys before rein sees them.
  If another app already holds the chord, Settings says so; pick another.
- **Include app text.** Also attach the window's accessibility text as a text file beside the
  picture (see below).

The page is only listed in the desktop app. Opened in the web app it says it is the desktop
app's; the phone app does not list it.

## Capturing

Switch to the window you want and press the shortcut. rein captures the window in front, then
comes to the front itself with the picture (and the text file, when there is one) in the draft
that was on screen when you pressed it:

- the **New thread** draft while it is open;
- otherwise the thread you have open, or the start screen's draft.

With no draft on screen (Settings or the pull requests page, say), rein opens the project chooser
and the capture goes to the draft you open from it. If you open none within two minutes, it is
dropped and a note says so.

A capture belongs to the draft and the computer that were in front when you pressed the shortcut.
If that computer disconnects or another one comes to the front before the capture finishes,
nothing is added and a note says why: a picture meant for one computer's thread never uploads to
another's. A capture also says so when the draft is offline or already holds the most
attachments a message can carry.

Pressing the shortcut while rein itself is in front captures nothing and asks you to switch to the
window first. The picture is a PNG, named after the app and window (`Terminal – npm run dev.png`),
and shows in the draft like any attached image, so you can draw on it before sending.

## App text

With **Include app text** on, rein reads the text the app exposes to accessibility tools (labels,
fields, document text) and attaches it as a `.txt` file named like the picture. The file starts
with a line saying what it is, the app's name and the window's title, then the text.

- It is bounded: at most 40,000 characters and 6,000 accessibility nodes, about a second and a
  half, and per-call timeouts for apps that answer slowly. Whatever was read by then is kept and
  the file says it was cut short.
- Not every app shares its text (many games, some editors and terminals share little). When an
  app shares none, or does not answer in time, only the picture is attached and the note says
  so.
- macOS needs the Accessibility permission for it; Wayland offers no way to read other windows'
  text, so the switch is off there.

## Each platform

| | macOS | Windows | Linux (Wayland) |
|---|---|---|---|
| Which window | The frontmost window | The foreground window | The one you pick in your desktop's screenshot picker |
| App name and title | Yes | Yes (the app's description, or its file name) | No: the portal does not say |
| App text | Accessibility API | UI Automation | Not available |
| Permissions | Screen Recording; Accessibility for app text | None | None; the picker asks each time |
| Shortcut | System hot key | System hot key | GlobalShortcuts portal |

**macOS.** Settings shows whether Screen Recording and Accessibility are allowed, with **Allow…**
(macOS's own prompt, which it shows only once) and **Open System Settings**. After you allow
Screen Recording, macOS may ask you to quit and reopen rein. Settings reads the permissions again
when you come back to it.

**Windows.** Nothing to allow. rein draws the window with `PrintWindow` (which includes GPU and
browser content), falling back to what is on screen, and leaves out the invisible resize border.

**Linux.** Window capture needs a Wayland session; X11 desktops are not supported, and Settings
says so. Each capture opens your desktop's screenshot picker (the xdg-desktop-portal Screenshot
portal) where you choose the window; closing the picker cancels quietly. The portal saves the
file where your desktop keeps screenshots, so a copy stays there too. The shortcut is offered to
the desktop through the GlobalShortcuts portal (GNOME 48 and later, KDE Plasma 6, Hyprland): your
desktop asks you to confirm it the first time and may let you change it. On a desktop without that
portal, Settings says so; add a keyboard shortcut in your desktop's settings that runs
`rein --capture-window`, which asks the running rein to capture.

## Privacy

A capture never leaves your computer until you send the message: the picture and text go into the
draft's tray and upload to the computer the draft is for, like any file you attach. Nothing is
captured while the feature is off, and only the window in front (or the one you pick) is captured,
never the whole screen.

## How it works

The desktop shell owns the shortcut, the capture and the permission checks
(`apps/desktop/src-tauri/src/capture/`); the view decides where the result goes
(`apps/ui/src/features/capture/`). The shell tells the view a capture started, captures, brings
rein to the front, then says it is ready; the view binds the capture to the draft on screen when it
starts and takes the result with two commands. See ADR-154 in [decisions.md](decisions.md).
