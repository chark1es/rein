# WSL on Windows

On a Windows desktop with Windows Subsystem for Linux (WSL), rein detects your installed Linux
distributions, lets you install headless `reind` into all of them in one click, and offers a
**Use WSL only** mode so a WSL distribution serves as "this computer" instead of Windows
([ADR-179](decisions.md#adr-179-wsl-headless-install-across-distributions-and-wsl-only-mode)).

## Detection

When the Windows desktop app starts, it checks whether WSL is installed (`WSLService` /
`LxssManager` and `System32\wsl.exe`) and lists distributions with `wsl.exe -l -v` under an
8-second timeout (ADR-125).

Internal container and VM helper distributions are skipped automatically (`docker-desktop`,
`docker-desktop-data`, `rancher-desktop*`, `podman-machine*`). Refreshing the list never boots a
stopped distribution that rein does not already manage. If a check times out or the list cannot
load, rein retries automatically with a delay of up to 30 seconds. If WSL is absent or the list
is empty, automatic checks stop. You can also choose
**Refresh** in Settings → Hosts → WSL.

## Installing rein in every WSL distribution

Open **Settings → Hosts → WSL** (or the **WSL distributions** section on the Welcome page) and
press **Install rein in WSL**. Nothing is installed until you press the button.

For each distribution, rein runs as that distribution's default user without `sudo`:

1. **Install `reind`** matching the desktop app's version, reusing the same SHA-256 checksum-verified
   release download as `install.sh` (`~/.local/bin/reind`, atomic replacement). Re-running is
   idempotent: a distribution already at the desktop's version or newer skips downloading.
2. **Dedicated loopback port and listener verification.** Each distribution gets its own stable port
   in `127.0.0.1:47801`–`47899` (saved in `wsl.json`), so multiple distributions never collide on a
   shared port. A failed probe gets one short retry. If the result is still uncertain, rein
   keeps the port assignment and leaves the installation alone. If another process owns the port,
   rein looks for a free one. If all 99 ports are occupied, the row offers **Retry**.
3. **Login-shell `PATH`.** Rein captures the distribution's login-shell `PATH` (`$SHELL -lc`) so
   harnesses and CLIs installed through `nvm`, `npm`, `bun`, or `cargo` are visible to `reind`
   (written to `~/.config/systemd/user/reind.service.d/10-wsl-path.conf` on systemd distros and
   exported in the supervised wrapper otherwise).
4. **Name the computer.** If the distribution has no custom name yet, rein sets it to
   `<distro> (<Windows computer>)` via `reind name` (ADR-141).
5. **Keep it running.**
   - Where `systemd` is active in the distribution, rein runs
     `reind --bind 127.0.0.1:<port> service install`, attempts passwordless `loginctl enable-linger`
     so the user manager survives after shell exit, and keeps a lightweight keepalive session while
     the desktop runs so WSL does not idle-terminate the distribution. If the distribution is
     terminated (for example via `wsl --terminate`), the desktop supervisor automatically brings
     `reind.service` back up with bounded backoff. If a previous installation uses another
     port such as 47800, rein checks the running service before moving it to its assigned port.
     Finish any turns and harness installs, then choose **Retry**. If rein cannot identify the
     service, check `systemctl --user status reind.service` in that distribution.
   - The original 2.7.0 service installer ignores the port setting. If that service uses 47800
     and the desktop also runs 2.7.0, retrying the same installer cannot move it. Once work
     finishes, update rein in the distribution to a newer release that supports changing the
     service port, then choose **Retry**. You can also update the desktop to a newer release
     and use **Install rein in WSL** to stage the upgrade.
   - Where `systemd` is not running, or the user manager is unreachable and there is no existing
     service unit, the desktop supervises `reind serve` with periodic health checks. Before
     sending either `SIGTERM` or `SIGKILL`, rein checks the launch record, PID, start time,
     executable, command and listening socket. If ownership is unclear, it leaves the process
     running.
   - Healthy checks run over loopback without starting a shell. A timeout blocks that connection
     attempt. Rein confirms the failure before disconnecting other sessions, including during
     **Refresh**. An identity mismatch disconnects sessions immediately. Repeated failures slow retries
     to once every 30 seconds. Thirty seconds of continuous health or **Retry** resets the delay.
6. **Connect and sign in.** For every connection and reconnection the desktop opens a socket
   inside the selected distribution and checks that the installed `reind` accepted it before
   sending credentials. This needs Bash 4.3+ with `/dev/tcp`, readable Linux `/proc`, `awk` and
   standard command-line tools including GNU `readlink`. Rein tests the bridge before showing
   **Running** or using a distribution as this computer. If the daemon restarts and the bridge
   rejects the old process, the next connection attempt checks the new process automatically.
   If Bash is missing, install it in that distribution and choose **Retry**. The WebView gets a
   one-use connection key. The daemon token stays out of the WebView and off Windows loopback.
   When you are
   signed in to rein-connect (including if you installed from Welcome before signing in, or once a
   waiting device is approved), the desktop signs each verified WSL daemon in to your account
   without a code (ADR-096), binding approval to the active client, the distro-side probed
   `journal_id`, and the current session. Each distribution becomes its own computer reachable from
   your phone and the hosted web app over the relay.

If one distribution fails (for example, missing `curl` or port exhaustion), the other distributions
still finish; the failed row shows the reason and a **Retry** button.

## Keeping WSL daemons updated

- At startup rein uses the installed daemon, even if an update is available. A verified
  computer can still sign in while its update is pending.
- After launch and once a minute, rein checks for managed distributions running an older
  version. It downloads and verifies the binary before restarting the daemon. Just before
  restart, it checks again for active turns, background work, running harness installs and open
  terminals. If the daemon reports turns and installs but cannot confirm whether background
  work is running, rein waits for ten quiet minutes before upgrading automatically. A new turn
  or install or an open terminal starts the wait over. The row shows
  **Update available** until the new version is serving. A later attempt reuses the downloaded binary.
- Older daemons can report turns but cannot report harness installs. Choose **Update** to
  download the new version. Once all installs have finished, choose **Restart and update** on
  that distribution. Rein checks again for active turns before restarting. Automatic updates
  never make this confirmation for you.
- **Systemd distributions** also advertise `reind`'s standalone updater (ADR-095), so **Update** and
  **Update all** in Settings → Hosts work from any device.

## Use WSL only

In **Settings → Hosts → WSL**, turn on **Use WSL only** and choose a distribution (your default
WSL distribution is preselected), then choose **Restart now**:

- The desktop app does **not** start the Windows `reind` sidecar.
- The chosen WSL distribution's `reind` (installed automatically only if missing; started
  immediately if already installed) acts as "this computer" (`LOCAL_MACHINE`, carried via
  `?wsl_primary=<distro>` so a saved direct LAN pairing is never deleted and never displaces the
  WSL-only primary).
- **Fallback:** if WSL is unavailable, no distributions are installed, or the chosen distribution
  is missing, fails to start, or produces no verified token at launch, rein falls back to the
  Windows daemon and shows a single notice explaining why, with a one-click **Switch to Windows**
  action in Settings → Hosts → WSL.
- Turning **Use WSL only** off and restarting returns to the Windows daemon (and restores any saved
  direct pairing) without reinstalling.

## Path translation

When you hand a Windows path to a WSL computer — typing or pasting a path in **Add project**, or
dragging and dropping files, folders, or path URIs onto a WSL composer or folder browser — rein
translates it to the distribution's Linux path:

- `C:\Users\alice\repo` → `/mnt/c/Users/alice/repo` (using `wslpath -u` inside the distribution when
  available, with a pure `/mnt/<drive>/...` fallback)
- `\\wsl$\Distro\home\alice\repo` and `\\wsl.localhost\Distro\home\alice\repo` → `/home/alice/repo`
- In WSL composers, dropped paths containing spaces are single-quoted (`'/mnt/c/My Projects/app'`)
  and dropping a path on the text box inserts it at the caret. When WebView2 withholds a
  folder path, the desktop routes the Explorer drop to the composer or **Add project** under
  the pointer. If Explorer sends only paths, rein inserts translated paths for files and
  folders. If the browser also supplies files, they attach once, including empty files.

## Development overrides (unsigned builds only)

In unsigned local builds (never in signed release builds):

- `REIN_WSL_LOCAL_REIND=<path>` installs a locally built Linux `reind` binary (verified by SHA-256
  across the copy) instead of downloading a published GitHub release.
- `REIN_WSL_DISTRO_FILTER=<prefix,...>` restricts WSL discovery to distributions whose names start
  with one of the listed prefixes (for testing against throwaway imported distributions).
