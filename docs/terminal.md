# Terminals

A terminal in rein runs on the computer you choose, inside the daemon (`reind`), and every device
that opens it sees the same shell (ADR-007).

## How long a terminal lives

The **X** on a terminal's tab asks before ending the shell and its jobs on every device. **Cancel**
has focus first. A shell that is still opening gets the same question. A tab whose shell has ended
goes away immediately. The **X** on the panel just hides it.

Opening another thread, Inbox or Settings, reloading or closing the app, and losing the connection
all leave the shell and its jobs running, even if you leave while the shell is still opening.
When you come back to the thread, on this device or another, its running
terminals are there as tabs, on the one you had in front (after a reload, the newest). A device
only takes part in a terminal's size once it has shown its tab. Any device paired with terminal
access can open, type in and close the terminals of a thread.

A terminal nobody views ends by itself (ADR-123, ADR-258):

| The terminal | Closes |
| --- | --- |
| runs a command, in the foreground, as a job or detached (`tmux`, `setsid`) | not while the command runs; then as a shell at its prompt |
| is a shell at its prompt | after an hour; a minute or so once its thread settles |
| has exited | after a minute (a failed project action: an hour) |

A thread does not settle by itself while a command you typed runs in one of its terminals. Settle it
yourself and the command keeps running. Project actions don't hold a thread open: `stopOnSettle` says
what happens to them. Clearing a worktree closes the shells left at their prompt in it; one that runs
a command, or that is open on a screen, keeps the worktree in use. Quitting `reind` ends every
terminal.

What runs inside WSL can't be seen from Windows, so a WSL shell follows the hour whatever it runs.

## Typing and pasting

What you type goes into a queue for that terminal and is written to the shell in order. A program
that is not reading its input (a running install, a hung command) only holds up its own terminal:
your other threads and terminals keep working. When more than 1 MiB is waiting, rein refuses more
input until the program catches up. Everything you send meanwhile, Ctrl+C too, waits behind the
stuck paste until the program reads it; closing the terminal always works (ADR-206).

A paste belongs to the terminal where you asked for it. If you leave, hide the panel or interrupt
the program while rein is reading the clipboard, a notice says that the paste was cancelled and that what you typed after it was discarded. The same
goes for a paste whose clipboard the browser does not let rein read. A paste event the browser sends
late is ignored then. rein removes
control characters from pasted or dropped text and lets you know when it does. Tabs and line breaks
stay in the text. In a shell without bracketed paste, a line break can run a command.

With an updated app and daemon, the shell receives the whole paste together. Typing on another
device waits behind it. If the sending device disconnects before it finishes, or the transfer takes
15 seconds, the daemon discards the unfinished paste and lets other input through. A paste must fit
in the 1 MiB input queue, including any brackets. With an older daemon it must fit in one message
(just under 512 KiB). Split longer text into smaller pastes (ADR-307).

From the moment you request a paste, rein holds what you type next, including Enter. An empty
clipboard releases those keys immediately. Otherwise an updated app waits for the daemon to accept
the paste. If the clipboard takes over ten seconds to respond, the paste is cancelled or refused,
or the connection ends before confirmation, rein drops those waiting keys and shows a notice.
Ctrl+C cancels the wait, discards any unfinished paste and sends the interrupt as soon as the
connection has room. It cannot undo a paste already sent.
The clipboard stays as it was. Check the line before trying again, since the shell might have
received a paste whose confirmation was lost.

When several devices view one terminal, a question the program asks the terminal (its cursor
position, its colours) gets one answer, even when a device falls behind and gets a new copy of the
screen (ADR-192, ADR-307). When you finish dragging a divider, rein sends the new grid size to the
computer. The terminal uses the smallest width and height requested by its viewers, even when
two devices change size together.

### Keys

| | macOS | Windows | Linux |
| --- | --- | --- | --- |
| Copy the selection | `⌘C` | `Ctrl+C` or `Ctrl+Shift+C` | `Ctrl+C` or `Ctrl+Shift+C` |
| Paste | `⌘V` | `Ctrl+V` or `Ctrl+Shift+V` | `Ctrl+Shift+V` |
| Find in the terminal | `⌘F` | `Ctrl+Shift+F` | `Ctrl+Shift+F` |

Everything else goes to the program. On Windows and Linux, copying with `Ctrl+C` clears the
selection, so the next `Ctrl+C` interrupts. On a Mac, `Ctrl+C` and `Ctrl+V` are always the shell's,
and on Linux `Ctrl+V` is. Find searches as you type and shows the match you are on; `Enter` and
`Shift+Enter` step through them, and `Escape` goes back to the terminal.

On a phone, drag to scroll; in a full-screen program the drag is a mouse wheel. The key row's `Ctrl`
applies to the next character you type or arrow you tap, so `Ctrl` then `c` interrupts.

## Links and selected text

- A web address opens in your browser. `localhost` means the terminal's computer, so it opens inside
  rein, like the same link in a message; hold `Ctrl` or `⌘` for your browser instead.
- `path:line` (also `path(line,column)` and Python's `File "path", line n`) opens the file in the IDE
  at that line, when the file is in the thread's workspace. Paths with spaces can be quoted, with
  the position inside or outside the quotes (`"my dir/index.ts:12"` or `"my dir/index.ts":12`).
  Paths are read against the workspace root. Files Git ignores are not linked. A full path under
  a workspace whose name has spaces is read whole, without quotes too. Signs such as `#`, `?`, `%` and
  brackets are part of a name. The phone has no IDE, so it
  links no files.
- Select output and choose **Add to chat** to put it in the thread's draft as a code block. In the IDE,
  where the composer is not on screen, a short notice says so.

**Settings → Appearance → Terminal text for screen readers** keeps the output where a screen reader
can read it. It is off by default because it slows long output.

## On a distant computer

At first the daemon sends a device 8 chunks or 64 KiB of output ahead of what it has drawn. As the
device's answers show what the link carries, that grows, up to 64 chunks or 1 MiB, so a program that
redraws often stays about one round trip behind instead of seconds (ADR-258). A slow link keeps the
small window, so a redraw never waits behind a long queue.

## Opening a terminal that is already running

A device that opens a running terminal, or catches up after falling behind, gets the screen the
other devices see rather than a replay of everything the shell printed (ADR-007). That screen
carries the state a program set, so a full-screen program keeps working (ADR-197):

- under vim, htop, less or an agent CLI, the shell's scrollback is still there and comes back when
  the program exits;
- mouse clicks and the wheel, arrow keys, bracketed paste (a multi-line paste stays one paste),
  focus reports, the scroll region, the cursor's shape and visibility, the window title and the
  current colours carry over;
- output that stopped in the middle of a colour code, a title or a multi-byte character continues
  correctly instead of printing as text, on new and older apps alike. An unfinished sequence over
  4 KiB is dropped rather than carried;
- a device taller than the others (a desktop next to a phone) gets the cursor on the shell's line,
  and leaving a full-screen program brings back the shell's colours and cursor;
- a question the program asked the terminal that the screen cut in half is answered once, by one
  device.

Each terminal keeps up to 5,000 lines of scrollback, and its lines take up no more than about
16 MiB: a very wide terminal keeps fewer lines (about 3,500 at 200 columns, 700 at 1,000). The
terminal library reserves room for up to 1,000 more rows as scrollback grows, so a very wide
terminal can use somewhat more memory than that (about 24 MB at 1,000 columns).

## The shell's environment

A terminal starts with the daemon's environment, minus things that belong to whoever started
`reind` rather than to the terminal:

- the tmux, screen or zellij session of the pane `reind` was started from (`TMUX`, `TMUX_PANE`,
  `STY`, `WINDOW`, `ZELLIJ*`), so `tmux` commands in a rein terminal don't act on that pane;
- rein's own secrets: the one-time pairing secret `REIN_PAIRING_PSK`, the MCP tokens, the relay
  key and the desktop's control marker.

It adds `TERM=xterm-256color`, `COLORTERM=truecolor` and `TERM_PROGRAM=rein`. When the daemon has no
locale at all (a macOS launch agent), it sets `LC_CTYPE` to `en_US.UTF-8` on macOS or `C.UTF-8` on
Linux, so prompts with symbols line up. fish gets `no-query-term` added to `fish_features` (unless
you set `query-term` yourself), so it doesn't wait for an answer at startup.

When rein runs from the Linux AppImage, the daemon drops the AppImage's own variables and library
paths when it starts, so agents and terminals use your system's programs and libraries.

## How each platform starts a shell

| Platform | Shell | Started as |
| --- | --- | --- |
| macOS | bash, zsh | a login shell (`-l`), like Terminal.app, so `~/.zprofile` and `~/.bash_profile` (Homebrew, your `PATH`) load |
| Linux | any | an interactive shell, as is |
| Windows | PowerShell, PowerShell 7 | UTF-8 console and pipeline encoding, then your profile |
| Windows | Command Prompt | `chcp 65001` (UTF-8) first |
| Windows | Git Bash, WSL | as the shell picker lists them |

Project actions (`rein.json`) run their command with the shell's own command flag and are not
affected.

## Startup and exit

A program that asks the terminal a question before your device has attached (its device type or
cursor position) is answered by the daemon, the way xterm.js would answer it. Once a device has
attached, that device normally answers. When it skips output while catching up, the daemon can
answer from the cursor position at the time the program asked.

On macOS and Linux the daemon watches the shell itself, so `exit` is reported within about half a
second even when a background job you started is still running; that job is then ended, as when
you close the terminal. Quitting rein closes every terminal at the same time.
