/**
 * Dev-only mock WSL shell (`?mock=1&wsl=mock` or `?mock=1&wsl=fallback`) for
 * UI verification and light/dark screenshots without running `wsl.exe`.
 *
 * Only ever activates when `MOCK_ALLOWED` is true (dev builds).
 */
import {
  setWslShellForTests,
  type WslShell,
  type WslStatusSnapshot,
  wslDevFixtureMode,
} from "@/lib/platform/wslShell";
import { translateWindowsPathForWsl } from "./wslPaths";

let installed = false;

export function installMockWslShell(): void {
  if (installed) return;
  const mode = wslDevFixtureMode();
  if (!mode) return;
  installed = true;

  let snapshot: WslStatusSnapshot =
    mode === "fallback"
      ? {
          available: true,
          wslOnly: true,
          wslOnlyDistro: "Fedora",
          activePrimaryDistro: null,
          restartRequired: false,
          fallbackNotice: { kind: "distro_missing", distro: "Fedora" },
          desktopVersion: "2.7.0",
          distros: [
            {
              name: "Debian",
              isDefault: true,
              running: true,
              wslVersion: 2,
              state: "running",
              verified: true,
              installedVersion: "2.7.0",
              port: 47801,
              systemd: true,
            },
            {
              name: "Ubuntu-24.04",
              isDefault: false,
              running: false,
              wslVersion: 2,
              state: "not_installed",
              verified: false,
              systemd: false,
            },
          ],
        }
      : {
          available: true,
          wslOnly: false,
          wslOnlyDistro: null,
          activePrimaryDistro: null,
          restartRequired: false,
          fallbackNotice: null,
          desktopVersion: "2.7.0",
          distros: [
            {
              name: "Debian",
              isDefault: true,
              running: true,
              wslVersion: 2,
              state: "running",
              verified: true,
              installedVersion: "2.7.0",
              port: 47801,
              systemd: true,
            },
            {
              name: "Ubuntu-24.04",
              isDefault: false,
              running: false,
              wslVersion: 2,
              state: "update_available",
              verified: true,
              installedVersion: "2.6.0",
              port: 47802,
              systemd: true,
            },
            {
              name: "Alpine",
              isDefault: false,
              running: false,
              wslVersion: 2,
              state: "not_installed",
              verified: false,
              systemd: false,
            },
          ],
        };

  const listeners = new Set<(next: WslStatusSnapshot) => void>();
  const publish = (next: WslStatusSnapshot) => {
    snapshot = next;
    for (const listener of [...listeners]) listener(snapshot);
  };

  const shell: WslShell = {
    state: async () => snapshot,
    installAll: async () => {
      publish({
        ...snapshot,
        distros: snapshot.distros.map(({ error: _error, ...d }, i) => ({
          ...d,
          running: true,
          state: "running",
          verified: true,
          installedVersion: snapshot.desktopVersion,
          port: d.port ?? 47801 + i,
        })),
      });
      return snapshot;
    },
    installDistro: async (distro) => {
      publish({
        ...snapshot,
        distros: snapshot.distros.map((d, i) => {
          if (d.name !== distro) return d;
          const { error: _error, ...rest } = d;
          return {
            ...rest,
            running: true,
            state: "running",
            verified: true,
            installedVersion: snapshot.desktopVersion,
            port: d.port ?? 47801 + i,
          };
        }),
      });
      return snapshot;
    },
    updateAll: async () => {
      publish({
        ...snapshot,
        distros: snapshot.distros.map((d) =>
          d.state === "update_available"
            ? { ...d, state: "running", verified: true, installedVersion: snapshot.desktopVersion }
            : d,
        ),
      });
      return snapshot;
    },
    setWslOnly: async (enabled, distro) => {
      publish({
        ...snapshot,
        wslOnly: enabled,
        wslOnlyDistro: distro,
        restartRequired: enabled !== (snapshot.activePrimaryDistro !== null),
        fallbackNotice: enabled ? snapshot.fallbackNotice : null,
      });
      return snapshot;
    },
    relaunch: async () => undefined,
    translatePath: async (distro, path) => translateWindowsPathForWsl(path, distro),
    dismissFallback: async () => {
      publish({ ...snapshot, fallbackNotice: null });
      return snapshot;
    },
    connectEndpoint: async (distro) => {
      const entry = snapshot.distros.find((d) => d.name.toLowerCase() === distro.toLowerCase());
      if (!entry?.verified || !entry.port) {
        throw new Error("unverified");
      }
      return {
        distro: entry.name,
        port: entry.port,
        wsUrl: entry.wsUrl ?? `ws://127.0.0.1:${entry.port}/ws`,
        token: entry.token ?? `mock-token-${entry.name}`,
        journalId: entry.journalId ?? `mock-journal-${entry.name}`,
      };
    },
    onState: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    onNativeDrop: () => () => {},
  };

  setWslShellForTests(shell);
}
