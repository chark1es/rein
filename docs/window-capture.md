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
  commands uses is refused too, because a global shortcut takes the keys before rein sees them;
  the other way round, while capture is on no command can be rebound onto its chord, and
  **Reset** moves a command whose default it is to its next shortcut. If another app already
  holds the chord, Settings says so; pick another. If rein ever cannot release an earlier
  shortcut, Settings says so, even with capture off and alongside a shortcut another app holds:
  it does nothing, but its keys may stay taken until you restart rein. On Windows, Ctrl+Alt is AltGr on many
  keyboard layouts, so the default can block a character you type (`Ctrl+Shift+Alt+C` is
  AltGr+Shift+C, "Ć" on a Polish layout); Settings says so next to the shortcut, and a chord
  without Alt avoids it.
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
and the capture goes to the draft of the project you **pick there**, once that draft is ready, and
nowhere else (a thread or another draft you open meanwhile does not count; **Add project…** from
the chooser continues into the new project's draft). If you close the chooser without a pick,
pick nothing within two minutes, or turn capture off meanwhile, the capture is dropped and a note
says why.

A capture belongs to the draft and the computer that were in front when you pressed the shortcut.
If that computer disconnects, the draft's host on it goes offline or is turned off, or another
computer comes to the front before the capture finishes, nothing is added and a note says why: a picture meant for one computer's thread never uploads to
another's. A capture also says so when the draft is offline or already holds the most
attachments a message can carry, and when rein was still loading as it started (it cannot tell
which draft it was for).

Pressing the shortcut while rein itself is in front captures nothing and asks you to switch to the
window first. The picture is a PNG, named after the app and window (`Terminal – npm run dev.png`),
and shows in the draft like any attached image, so you can draw on it before sending.

## App text

With **Include app text** on, rein reads the text the app exposes to accessibility tools (labels,
buttons, fields, and the part of a document that is on screen) and attaches it as a `.txt` file
named like the picture. The file starts with a line saying what it is, the app's name and the
window's title, then the text.

- Documents give only what they show: a terminal's scrollback or a file's other pages are not
  read (Windows reads a document's visible ranges, macOS a text area's visible characters).
- Password and secure fields are never read, even when an app does not mask them, and neither is
  anything inside them. Whole values are read only from controls rein can tell are one-line
  fields; when the app cannot say what an element is, or answers too slowly, rein skips it and
  everything inside it rather than guess.
- It can still hold text the picture does not show, such as a page's off-screen links or a
  hidden tab's name. Read the file in the draft before sending if that matters.
- The text must come from the window in the picture: the same app, the same window, the same
  full title and the same frame, checked before and after the text is read. If you switch tabs
  while it is read, the window has no title, another window of the app has the same title, or
  rein cannot list the app's other windows to check, rein attaches only the picture. Two tabs
  with exactly the same title cannot be told apart this way.

- It is bounded: at most 40,000 characters and 6,000 accessibility nodes, about a second and a
  half, and per-call timeouts for apps that answer slowly. rein asks for one element at a time
  and checks the time between calls, so it stops asking the app once the time is up. Whatever
  was read by then is kept and the file says it was cut short. While a slow app's text is still
  being read, the next capture attaches only the picture rather than read a second time beside
  it.
- Not every app shares its text (many games, some editors and terminals share little). When an
  app shares none, or does not answer in time, only the picture is attached and the note says
  so.
- macOS needs the Accessibility permission for it; Wayland offers no way to read other windows'
  text, so the switch is off there.

## Each platform

| | macOS | Windows | Linux (Wayland) |
|---|---|---|---|
| Which window | The frontmost app's front window (none if that app has no window) | The foreground window | Whatever you pick in your desktop's screenshot picker |
| App name and title | Yes | Yes (the app's description, or its file name) | No: the portal does not say |
| App text | Accessibility API | UI Automation | Not available |
| Permissions | Screen Recording; Accessibility for app text | None | None; the picker asks each time |
| Shortcut | System hot key | System hot key | GlobalShortcuts portal |

**macOS.** Settings shows whether Screen Recording and Accessibility are allowed, with **Allow…**
(macOS's own prompt, which it shows only once) and **Open System Settings**. After you allow
Screen Recording, macOS may ask you to quit and reopen rein. Settings reads the permissions again
when you come back to it.

**Windows.** Nothing to allow. rein draws the window with `PrintWindow` (which includes GPU and
browser content) and leaves out the invisible resize border. If the window cannot be drawn that
way the capture fails with a note: rein never copies the screen instead, since that could show
whatever is over the window.

**Linux.** Window capture needs a Wayland session; X11 desktops are not supported, and Settings
says so. Each capture opens your desktop's screenshot picker (the xdg-desktop-portal Screenshot
portal) where you choose what to capture; the picker decides the scope, so it may be a window,
an area or the whole screen. Closing the picker cancels quietly and leaves you where you were; a
picker that does not answer within five minutes is given up. GNOME's portal also keeps its own
copy of each screenshot in your Pictures folder; rein leaves it there (it is your file), so
delete it yourself if you do not want it. The shortcut is offered to the desktop through the
GlobalShortcuts portal (GNOME 48 and later, KDE Plasma 6, Hyprland): your desktop asks you to
confirm it the first time and may let you change it. Until it answers, Settings says it is waiting
and the shortcut does nothing. Then Settings shows the keys in your desktop's own words, and rein
keeps its own commands off those keys, not off the ones it asked for. If your desktop chose keys
one of rein's commands uses (say `Ctrl+Alt+M`, which chooses the model), Settings and the
Keyboard shortcuts dialog say so and rein leaves that command alone; change the shortcut in your
desktop's keyboard settings. If rein cannot read your desktop's description of the keys, it says
it cannot check them. If the desktop has no such portal, or does not bind the shortcut, Settings says so; add a keyboard
shortcut in your desktop's settings that runs `rein --capture-window` (exactly that, nothing else),
which asks the running rein to capture. The flag does nothing on macOS, Windows or X11.

## Privacy

Like any file you attach, a capture uploads to the computer the draft is for **as soon as it is
added to the draft**, before you send the message. Nothing is captured while the feature is off.
On macOS and Windows only the window in front is captured, never the whole screen; on Wayland your
desktop's picker decides what is captured.

Turning **Capture windows** off takes effect at once: a capture still running, and one waiting for
you to pick a project, are dropped, and nothing is attached. Turning **Include app text** off
drops text not yet attached. If rein cannot save the change, Settings says so; turning something
off still applies until rein restarts.

## How it works

The desktop shell owns the shortcut, the capture and the permission checks
(`apps/desktop/src-tauri/src/capture/`); the view decides where the result goes
(`apps/ui/src/features/capture/`). The shell tells the view a capture started, captures, brings
rein to the front, then says it is ready; the view binds the capture to the draft on screen when it
starts and takes the result with two commands. See ADR-154 in [decisions.md](decisions.md).
