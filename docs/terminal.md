# Terminals

A terminal in rein runs on the computer you choose, inside the daemon (`reind`), and every device
that opens it sees the same shell (ADR-007). Closing the app or losing the connection leaves the
shell running; a terminal nobody views is closed after a while (an hour while it runs, a minute
after it exits, ADR-123).

## Typing and pasting

What you type goes into a queue for that terminal and is written to the shell in order. A program
that is not reading its input (a running install, a hung command) only holds up its own terminal:
your other threads and terminals keep working. When more than 1 MiB is waiting, rein refuses more
input until the program catches up. Everything you send meanwhile, Ctrl+C too, waits behind the
stuck paste until the program reads it; closing the terminal always works (ADR-206).

When several devices view one terminal, a question the program asks the terminal (its size, its
colours) gets exactly one answer (ADR-192).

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
attached, that device answers.

On macOS and Linux the daemon watches the shell itself, so `exit` is reported within about half a
second even when a background job you started is still running; that job is then ended, as when
you close the terminal. Quitting rein closes every terminal at the same time.
