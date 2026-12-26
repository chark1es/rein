# Dev servers

When an agent or a terminal in a thread starts a dev server (`npm run dev`, `python -m
http.server`, `cargo run` with a web UI), the thread's **Preview** tab lists it under
**Servers**, and **Open** shows the page right there, whichever device you are on. This page
describes what is listed, how a page reaches another device, how long a server keeps running,
and what you can switch off. The decision records are ADR-158 and ADR-203 in
[decisions.md](decisions.md).

## What is listed

- A server is a TCP port that a process **descended from the thread's harness session or from one
  of its terminals** listens on, on loopback (`127.0.0.1`, `::1`) or on every interface (`0.0.0.0`,
  `::`). A server bound to another `127.x.x.x` address is left out, because the tunnel dials only
  `127.0.0.1` and `::1`. Each row reads `localhost:<port>`, the process name (`node`, `python3`) and whether the
  agent or a terminal started it.
- **A server that left the agent's process tree still counts.** Agents usually start servers as
  `npm run dev &` or with `nohup`/`setsid`; the shell that started it exits at once and the server
  is re-parented to the system. rein still lists it when it is in the agent's workload: its cgroup
  on Linux with delegated cgroups, its job object on Windows, the processes rein saw in the agent's
  tree, the agent's process group, or (on macOS and Linux without cgroups) the launch marker
  `REIN_AGENT_LAUNCH` every agent process inherits. A terminal's server is found the same way
  through the terminal's workload.
- **Not listed:** the harness's own ports (OpenCode's server, for example), which belong to the
  harness, not to the work. That holds when the harness runs behind a launcher too: a port the
  session reports as its own is left out whichever process holds it, and so is any port of the
  launchers below the session's process down to the first real program (`opencode.cmd` on Windows
  runs `cmd.exe`, then a `node` shim, then `opencode`). Also not listed: a browser's DevTools
  endpoint (a command line with `--remote-debugging-port=`, such as the headless Chrome a browser
  MCP drives); and an MCP server the agent CLI started itself (in the CLI's own process group, its
  direct child, or on Windows under only `cmd`/`npx`/`node` launchers, with an MCP server's
  command line such as `mcp-remote`, `@playwright/mcp` or `mcp-server-…`). Agents run
  each command in a process group of its own, so an MCP server the agent's shell started on
  purpose is still listed. A server bound to one LAN address only is left out too, because it is
  not reachable as `localhost`.
- How ports are read: `/proc/net/tcp{,6}` and `/proc/<pid>/fd` on Linux; `ps` and `lsof` on macOS;
  `GetExtendedTcpTable` and a Toolhelp process snapshot on Windows. Only the processes a thread
  owns have their sockets read, plus, where launches are sampled (macOS, Linux without cgroups),
  processes started after the oldest live agent, whose environment marker is then read only if
  they listen. Command lines are read only for processes that listen.
- **No polling from the app.** The panel asks the computer to watch the thread; the daemon pushes
  a new list only when it changes. A forwarded page that is still in use (in the app or in your
  browser) keeps its own thread watched too. While nothing watches, the daemon scans nothing;
  while something does, it scans every two seconds, and every 30 seconds while the app's window
  is hidden or minimized (showing it scans at once). A new watch costs one scan. `REIN_PORT_DISCOVERY=0` in the daemon's environment turns
  discovery off, and the list says so.

## How long a server keeps running, and Stop

- **An idle agent session stays while its server listens.** rein ends a harness session that sat
  idle for the idle timeout (10 minutes by default, ADR-123), and ending a session ends everything
  its agent started. So when the timeout passes, rein first checks whether a server the agent
  started is listening (one scan, no request is sent to the server). If one is, the session is
  kept for another stretch; the check repeats each time the timeout passes again, and once no
  agent server listens the session ends as before. A session is kept this way for at most a day
  since its last activity. If the check itself fails, the session is kept for at most two more
  stretches. A terminal's server keeps nothing: terminals live on their own.
- **A sleep or a network change ends an idle session early** (ADR-251). When the computer slept, a
  VPN came up or went down, or it joined another network, the agent's open connection to its
  provider is dead, and your next message would wait minutes on it. rein ends the idle session
  after 10 seconds instead, and the next message resumes the conversation. The same check comes
  first, so a session whose server listens is kept. Windows notices neither.
- **Settling or archiving a thread still ends everything**, servers included, at once, as does
  stopping the agent with a force stop. With `REIN_PORT_DISCOVERY=0` nothing is listed, so idle
  sessions end on the timeout as before.
- **Stop.** Each row has a quiet Stop button on a device paired with terminal access (the same
  permission a tunnel needs: a terminal could `kill` it too). The computer scans again to check
  that the thread really owns the port, never signals the agent's harness or the daemon itself, and
  ends the server's process group (a `npm run dev` is npm, a shell and node): SIGTERM, then
  SIGKILL after 3 seconds if anything is left. When the server shares a group rein keeps (the
  harness's, a terminal shell's), only the server process is signalled. On Windows it runs
  `taskkill /T`, then `taskkill /T /F`. The row leaves the list when the server is gone. When the
  computer cannot tell which process holds the port (it will not report its start time), nothing
  is signalled and the row says so. An older computer does not offer Stop.

## Opening a page

| Where you are | What **Open** does |
|---|---|
| The same computer (the desktop app with its own daemon, or a browser on `127.0.0.1`) | Loads `http://localhost:<port>/` in the Preview tab. |
| The desktop app, server on another computer or in a WSL distro | Starts a **local forward**: the app listens on `127.0.0.1` and carries each connection through the **preview tunnel** to the server. The forward takes the server's own port when nothing on this device uses it (on IPv4 or IPv6), so the page opens at `http://localhost:<port>/`, the same address as on the server's computer; otherwise it takes a free port. Made again while the app stays open (after a reload of the page or a restart of the server), it asks for the same port, so the page keeps its cookies and storage. The page loads from the forward in the Preview tab; the arrow button opens the same address in your browser. |
| The phone app | The same forward, inside the app. The button reads **Open on this device** and the page opens in the panel sheet's Preview segment. |
| The hosted web app (`/app/`) or a plain browser | Can't open it: a browser cannot listen on a port. The list says to open the thread in the desktop or phone app. |

- A WSL distro counts as this computer for paths, but its `localhost` is its own under WSL's
  default networking: a Windows server on the same port would answer `localhost` in its place. Its
  servers go through a forward and the tunnel, which the daemon dials inside the distro. With the
  tunnel turned off in the distro, they open at this computer's `localhost` as before (ADR-205). In
  the Browser tab, a `localhost` port the thread does not list (a server you started in your own
  terminal) still opens at this computer's `localhost`; an agent's tab is refused it.
- The page runs on its own origin (`localhost:<port>` or `127.0.0.1:<forward>`), never the app's:
  it cannot read rein, its storage or its cookies, and it cannot navigate the app's window. It
  keeps its own storage and scripts, as a dev server needs.
- A forward opened in the Preview tab lasts while the tab shows its page, and stops a few seconds
  after nothing shows it (you closed the phone's sheet, or another tab or thread is in front). When
  the page shows again, it first opens a live forward (the same one if it is still running, or a new
  one) and only then loads, so it never loads an address that has stopped or that your device has
  since given to another server's forward. One you opened in your browser lasts until its server is
  gone, whether or not the Preview tab is open.
- **A restart is not "gone".** A server that drops out of the list, or a tunnel the computer
  refuses, starts a ten-second grace; the forward stops only if the server is still not listed
  when it ends. So a dev server that restarts on save (`node --watch`, nodemon, Django's
  `runserver`) keeps its page and its address. A forward stops at once when the tunnel is turned
  off or the device may not tunnel, when the computer is removed from the app, when the app's
  page reloads or takes an interface update, or when the app quits. A page on screen while the
  tunnel is off says so, and opens a new forward once the tunnel is back on.
- **Reload** on a server page opens it through a live forward: if the old one stopped (the server
  was down for longer than the grace), it starts a new one and the page moves to its address.
  **Open in browser**, in the list or on the page's toolbar, does the same before it hands the
  browser an address, so the browser never gets a closed port; it is off while the page can't open
  (the tunnel is off, or the computer hasn't listed the thread's servers). A forward
  outlives a dropped connection: the page's next request opens a new tunnel on the new
  connection, and a connection that is only degraded (same encrypted session, path coming back)
  keeps its open sockets. Any program of yours on your device can connect to a forward's port while
  it is open, the same as with `ssh -L`, including programs whose sockets speak IPv6 and IPv4 at
  once (PowerShell 7, Java). A connection from another user's process, or one whose owner rein
  cannot find, is refused on Linux, macOS and Windows (ADR-216); the phone does not check. On macOS
  that check runs `lsof` for each connection, which can take up to a second on a busy Mac. The same-port check runs only when the
  forward starts: on macOS a server on this device that starts later on that port (one that sets
  `SO_REUSEADDR`, or listens only on `::1`) can still take `localhost:<port>` from the forward.
- If the operating system takes a forward's listener away (a phone app in the background) or the
  app runs out of file descriptors, the forward waits and retries instead of spinning, and a lost
  listener stops the forward; the next Open makes a new one on the same port.

## The preview tunnel

- A tunnel is one TCP connection the daemon opens **to a port the thread's list names**, on the
  loopback address the thread's own socket listens on: `127.0.0.1` for an IPv4 server, `::1` for
  an IPv6 one, never "the other family first". The client names a thread and a port, never a
  host, so the tunnel is not a general proxy: a port the thread did not start, another thread's
  port and any other address are refused before anything is dialled.
- **Ownership is checked right before each dial.** The daemon trusts its list when it names this
  thread's port and the last scan worked and is under four seconds old, so a page's burst of
  connections waits for one scan; otherwise it scans again first. A scan that fails or times out
  refuses the tunnel, so a port another process took since the list was read is never reached.
- A connection holds at most 64 tunnels, counting the ones still opening; an open waiting for a
  scan or a dial ends as soon as the setting is turned off or the connection closes, and never
  dials after it. At the cap, a tunnel that carried nothing for 5 minutes (a browser's idle
  keep-alive socket) gives its place to the new one. Idle tunnels are never closed otherwise, so a
  dev server's quiet hot-reload socket stays open.
- **Page bytes wait behind the thread.** Tunnel bytes have their own small queue on the
  connection: thread events, terminal output and approvals go first, and one tunnel frame goes
  for every four of theirs while both wait. A page loading never delays a turn by more than a few
  frames, and several pages loading at once can no longer drop the connection (ADR-205).
- Bytes travel as `tunnel_data` binary frames inside the same end-to-end encrypted connection as
  everything else (direct or through the relay; see [transport.md](transport.md)). Each direction
  has a 256 KiB credit window acknowledged with `tunnel_ack` frames, so a slow phone slows the
  page instead of filling the daemon's memory. A client that breaks the protocol loses the tunnel:
  bytes past its window, more than 1,024 frames waiting for a server that does not read, anything
  after its end-of-stream, or an ack for bytes it was never sent. HTTP, WebSockets (hot reload)
  and TLS all pass through unchanged, because the tunnel carries raw bytes.
- **Settings → Sharing & access → Preview tunnel**, on each computer, is on by default. Off
  refuses new tunnels and closes open ones at once; the list on other devices says it is off.
  Pages on the same computer still open, because they need no tunnel. The setting is stored in
  `preview-tunnel.json` in the daemon's data folder; a file that exists but cannot be read counts
  as off.
- **Who may open a tunnel.** Listing servers needs only the `view` permission. Opening a tunnel
  needs `terminal`, because it is a TCP connection into the computer, as a terminal is; a device
  paired without it sees the list and a note saying why it can't open them. Changing the setting
  needs `admin`.

## In the Browser tab

The desktop app on macOS and Windows also opens a thread's `localhost` in its **Browser** tab, with
an address bar, tabs and the element picker. The same rules apply: from another computer a tab
reaches only the ports the thread's list names. On Windows and macOS 14+ it does so through a
SOCKS listener of the app rather than one forward per page, so every `localhost` connection the
page makes (an API on another port, a WebSocket) reaches the thread's computer and the page keeps
its own address (ADR-216). The Preview tab and the phone keep their forwards: the Preview page
lives inside the app's own window, which must keep reaching this computer's rein, and an iPhone's
browser engine never hands `localhost` to a proxy. See [browser.md](browser.md).

## The phone

The panel sheet always has a **Preview** segment. With nothing open it shows the thread's servers,
or why there are none to show: nothing running, the tunnel turned off on that computer, or a
computer that needs a newer rein, and says a preview comes from an HTML file in a message or a
server in the list (the phone has no Files tab). An open file or server page has a button back to
the list. Closing the sheet stops the page's forward a few seconds later; open the sheet again and
the page opens a live forward before it loads.
Android's app bridge carries only JSON, so there the phone's forward moves page bytes as base64
text both ways (a third the size of a list of numbers), and it acknowledges a burst of page bytes
once rather than chunk by chunk.

## Older computers

A daemon before this feature does not report `local_servers` in its hello; the Servers list then
says to update rein on that computer. A newer daemon's frames are ignored by an older app.
