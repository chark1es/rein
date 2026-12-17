# WSL on Windows

On a Windows desktop with Windows Subsystem for Linux (WSL), rein detects your installed Linux
distributions, lets you install headless `reind` into all of them in one click, and offers a
**Use WSL only** mode so a WSL distribution serves as "this computer" instead of Windows
([ADR-164](decisions.md#adr-164-wsl-headless-install-across-distributions-and-wsl-only-mode)).

## Detection

When the Windows desktop app starts, it checks whether WSL is installed (`WSLService` /
`LxssManager` and `System32\wsl.exe`) and lists distributions with `wsl.exe -l -v` under an
8-second timeout (ADR-125).

Internal container and VM helper distributions are skipped automatically (`docker-desktop`,
`docker-desktop-data`, `rancher-desktop*`, `podman-machine*`). Refreshing the list never boots a
stopped distribution that rein does not already manage.

## Installing rein in every WSL distribution

Open **Settings → Hosts → WSL** (or the **WSL distributions** section on the Welcome page) and
press **Install rein in WSL**. Nothing is installed until you press the button.

For each distribution, rein runs as that distribution's default user without `sudo`:

1. **Install `reind`** matching the desktop app's version, reusing the same SHA-256 checksum-verified
   release download as `install.sh` (`~/.local/bin/reind`, atomic replacement). Re-running is
   idempotent: a distribution already at the desktop's version or newer skips downloading.
2. **Dedicated loopback port.** Each distribution gets its own stable port in `127.0.0.1:47801`–`47899`
   (saved in `wsl.json`), so multiple distributions never collide on a shared port.
3. **Name the computer.** If the distribution has no custom name yet, rein sets it to
   `<distro> (<Windows computer>)` via `reind name` (ADR-141).
4. **Keep it running.** Where `systemd` is active in the distribution, rein runs
   `reind --bind 127.0.0.1:<port> service install` so `reind.service` stays enabled and restarts
   itself. Where `systemd` is not running, the desktop app starts `reind serve` and keeps it alive
   while the desktop runs.
5. **Connect and sign in.** The desktop connects directly over loopback (fast path). When you are
   signed in to rein-connect, the desktop signs each WSL daemon in to your account without a code
   (ADR-096), so each distribution becomes its own computer reachable from your phone and the hosted
   web app over the relay.

If one distribution fails (for example, missing `curl`), the other distributions still finish; the
failed row shows the reason and a **Retry** button.

## Keeping WSL daemons updated

- **Systemd distributions** advertise `reind`'s standalone updater (ADR-095), so **Update** and
  **Update all** in Settings → Hosts work from any device.
- **After a desktop update**, any installed WSL distribution behind the desktop's version shows
  **Update available** in Settings → Hosts → WSL with **Update** and **Update all**.

## Use WSL only

In **Settings → Hosts → WSL**, turn on **Use WSL only** and choose a distribution (your default
WSL distribution is preselected), then choose **Restart now**:

- The desktop app does **not** start the Windows `reind` sidecar.
- The chosen WSL distribution's `reind` (installed automatically if missing) acts as "this computer"
  for new chats, Add project, terminals, and harnesses.
- **Fallback:** if WSL is unavailable, no distributions are installed, or the chosen distribution
  is missing or fails to start at launch, rein falls back to the Windows daemon and shows a single
  notice explaining why, with a one-click **Switch to Windows** action in Settings → Hosts → WSL.
- Turning **Use WSL only** off and restarting returns to the Windows daemon without reinstalling.

## Path translation

When you hand a Windows path to a WSL computer — typing or pasting a path in **Add project**, or
dragging and dropping files or folders onto a WSL composer or folder browser — rein translates it
to the distribution's Linux path:

- `C:\Users\alice\repo` → `/mnt/c/Users/alice/repo` (using `wslpath -u` inside the distribution when
  available, with a pure `/mnt/<drive>/...` fallback)
- `\\wsl$\Distro\home\alice\repo` and `\\wsl.localhost\Distro\home\alice\repo` → `/home/alice/repo`

## Development overrides (unsigned builds only)

In unsigned local builds (never in signed release builds):

- `REIN_WSL_LOCAL_REIND=<path>` installs a locally built Linux `reind` binary (verified by SHA-256
  across the copy) instead of downloading a published GitHub release.
- `REIN_WSL_DISTRO_FILTER=<prefix,...>` restricts WSL discovery to distributions whose names start
  with one of the listed prefixes (for testing against throwaway imported distributions).
