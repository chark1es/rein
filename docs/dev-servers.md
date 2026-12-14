# Dev servers

When an agent or a terminal in a thread starts a dev server (`npm run dev`, `python -m
http.server`, `cargo run` with a web UI), the thread's **Preview** tab lists it under
**Servers**, and **Open** shows the page right there, whichever device you are on. This page
describes what is listed, how a page reaches another device, and what you can switch off. The
decision record is ADR-139 in [decisions.md](decisions.md).

## What is listed

- A server is a TCP port that a process **descended from the thread's harness session or from one
  of its terminals** listens on, on loopback (`127.0.0.1`, `::1`) or on every interface (`0.0.0.0`,
  `::`). Each row reads `localhost:<port>`, the process name (`node`, `python3`) and whether the
  agent or a terminal started it.
- The harness process's own ports are left out (OpenCode's server, for example): they belong to
  the harness, not to the work. A server bound to one LAN address only is left out too, because it
  is not reachable as `localhost`.
- A server whose parent exited and that re-parented itself away from the thread (a daemonised
  `setsid` server) is no longer a descendant and is not listed. Run servers in the foreground of a
  terminal or as a background job of the agent's shell.
- How ports are read: `/proc/net/tcp{,6}` and `/proc/<pid>/fd` on Linux; `ps` and `lsof` on macOS;
  `GetExtendedTcpTable` and a Toolhelp process snapshot on Windows. Only the processes a thread
  owns have their sockets read.
- **No polling from the app.** The panel asks the computer to watch one thread; the daemon pushes
  a new list only when it changes. While no panel watches, the daemon scans nothing; while one
  does, it scans every two seconds. `REIN_PORT_DISCOVERY=0` in the daemon's environment turns
  discovery off, and the list says so.

## Opening a page

| Where you are | What **Open** does |
|---|---|
| The same computer (the desktop app with its own daemon, or a browser on `127.0.0.1`) | Loads `http://localhost:<port>/` in the Preview tab. |
| The desktop app, server on another computer | Starts a **local forward**: the app listens on `127.0.0.1:<free port>` and carries each connection through the **preview tunnel** to the server. The page loads from the forward in the Preview tab; the arrow button opens the same address in your browser. |
| The phone app | The same forward, inside the app. The button reads **Open on this device** and the page opens in the panel sheet's Preview segment. |
| The hosted web app (`/app/`) or a plain browser | Can't open it: a browser cannot listen on a port. The list says to open the thread in the desktop or phone app. |

- The page runs on its own origin (`localhost:<port>` or `127.0.0.1:<forward>`), never the app's:
  it cannot read rein, its storage or its cookies, and it cannot navigate the app's window. It
  keeps its own storage and scripts, as a dev server needs.
- A forward lasts until the server leaves the list, the tunnel is turned off, or the app quits. It
  outlives a dropped connection: the page's next request opens a new tunnel on the new
  connection. Any program on your device can connect to a forward's port while it is open, the
  same as with `ssh -L`.

## The preview tunnel

- A tunnel is one TCP connection the daemon opens to `127.0.0.1` (then `::1`) **on a port the
  thread's list names**. The client names a thread and a port, never a host, so the tunnel is not
  a general proxy: a port the thread did not start, another thread's port and any other address
  are refused before anything is dialled.
- Bytes travel as `tunnel_data` binary frames inside the same end-to-end encrypted connection as
  everything else (direct or through the relay; see [transport.md](transport.md)). Each direction
  has a 256 KiB credit window acknowledged with `tunnel_ack` frames, so a slow phone slows the
  page instead of filling the daemon's memory. HTTP, WebSockets (hot reload) and TLS all pass
  through unchanged, because the tunnel carries raw bytes.
- **Settings → Sharing & access → Preview tunnel**, on each computer, is on by default. Off
  refuses new tunnels and closes open ones at once; the list on other devices says it is off.
  Pages on the same computer still open, because they need no tunnel. The setting is stored in
  `preview-tunnel.json` in the daemon's data folder; a file that exists but cannot be read counts
  as off.
- **Who may open a tunnel.** Listing servers needs only the `view` permission. Opening a tunnel
  needs `terminal`, because it is a TCP connection into the computer, as a terminal is; a device
  paired without it sees the list and a note saying why it can't open them. Changing the setting
  needs `admin`.

## Older computers

A daemon before this feature does not report `local_servers` in its hello; the Servers list then
says to update rein on that computer. A newer daemon's frames are ignored by an older app.
