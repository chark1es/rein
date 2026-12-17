import { afterEach, describe, expect, it, vi } from "vitest";
import {
  setWslShellForTests,
  type WslShell,
  type WslStatusSnapshot,
} from "@/lib/platform/wslShell";
import {
  connectableWslDistros,
  dismissWslFallback,
  getWslState,
  installAllWsl,
  onWslComputersChange,
  refreshWslState,
  resetWslStoreForTests,
  setWslOnlyMode,
  translatePathForWsl,
} from "./wslStore";

function makeSnapshot(overrides: Partial<WslStatusSnapshot> = {}): WslStatusSnapshot {
  return {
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
        wsUrl: "ws://127.0.0.1:47801/ws",
        token: "tok-debian",
      },
      {
        name: "Ubuntu",
        isDefault: false,
        running: false,
        wslVersion: 2,
        state: "not_installed",
        systemd: false,
      },
    ],
    ...overrides,
  };
}

function makeFakeShell(initial: WslStatusSnapshot): WslShell {
  let snap = initial;
  return {
    state: vi.fn(async () => snap),
    installAll: vi.fn(async () => {
      snap = {
        ...snap,
        distros: snap.distros.map((d, i) => ({
          ...d,
          running: true,
          state: "running",
          verified: true,
          installedVersion: snap.desktopVersion,
          port: d.port ?? 47801 + i,
          wsUrl: d.wsUrl ?? `ws://127.0.0.1:${47801 + i}/ws`,
          token: d.token ?? `tok-${d.name}`,
        })),
      };
      return snap;
    }),
    installDistro: vi.fn(async () => snap),
    updateAll: vi.fn(async () => snap),
    setWslOnly: vi.fn(async (enabled, distro) => {
      snap = { ...snap, wslOnly: enabled, wslOnlyDistro: distro, restartRequired: true };
      return snap;
    }),
    relaunch: vi.fn(async () => undefined),
    translatePath: vi.fn(async (_distro, path) =>
      path === "C:\\custom\\proj" ? "/c/custom/proj" : "/mnt/c/proj",
    ),
    dismissFallback: vi.fn(async () => {
      snap = { ...snap, fallbackNotice: null };
      return snap;
    }),
    onState: vi.fn(() => () => undefined),
  };
}

describe("wslStore", () => {
  afterEach(() => {
    resetWslStoreForTests();
    setWslShellForTests(null);
  });

  it("exposes running non-primary WSL distros and omits the active WSL-only primary", async () => {
    const shell = makeFakeShell(makeSnapshot());
    setWslShellForTests(shell);
    const changes = vi.fn();
    const stop = onWslComputersChange(changes);

    await refreshWslState();
    expect(connectableWslDistros().map((d) => d.name)).toEqual(["Debian"]);
    expect(changes).toHaveBeenCalledTimes(1);

    await installAllWsl();
    expect(connectableWslDistros().map((d) => d.name)).toEqual(["Debian", "Ubuntu"]);
    expect(changes).toHaveBeenCalledTimes(2);

    // When Debian is the active WSL-only primary (LOCAL_MACHINE), only Ubuntu
    // is kept as an extra direct WSL client.
    setWslShellForTests(
      makeFakeShell(
        makeSnapshot({
          wslOnly: true,
          activePrimaryDistro: "Debian",
          distros: [
            {
              name: "Debian",
              isDefault: true,
              running: true,
              wslVersion: 2,
              state: "running",
              verified: true,
              port: 47801,
              systemd: true,
              wsUrl: "ws://127.0.0.1:47801/ws",
              token: "tok-debian",
            },
            {
              name: "Ubuntu",
              isDefault: false,
              running: true,
              wslVersion: 2,
              state: "running",
              verified: true,
              port: 47802,
              systemd: false,
              wsUrl: "ws://127.0.0.1:47802/ws",
              token: "tok-ubuntu",
            },
          ],
        }),
      ),
    );
    await refreshWslState();
    expect(connectableWslDistros().map((d) => d.name)).toEqual(["Ubuntu"]);
    stop();
  });

  it("toggles WSL-only mode and clears fallback notices", async () => {
    const shell = makeFakeShell(
      makeSnapshot({
        wslOnly: true,
        fallbackNotice: { kind: "distro_missing", distro: "Fedora" },
      }),
    );
    setWslShellForTests(shell);

    await refreshWslState();
    expect(getWslState().snapshot?.fallbackNotice).toEqual({
      kind: "distro_missing",
      distro: "Fedora",
    });

    await dismissWslFallback();
    expect(getWslState().snapshot?.fallbackNotice).toBeNull();

    await setWslOnlyMode(false, null);
    expect(getWslState().snapshot?.wslOnly).toBe(false);
    expect(getWslState().snapshot?.restartRequired).toBe(true);
  });

  it("translates Windows paths using the shell wslpath with a pure fallback", async () => {
    const shell = makeFakeShell(makeSnapshot());
    setWslShellForTests(shell);
    expect(await translatePathForWsl("Debian", "C:\\custom\\proj")).toBe("/c/custom/proj");
    expect(await translatePathForWsl("Debian", "/home/alice/proj")).toBe("/home/alice/proj");

    setWslShellForTests(null);
    expect(await translatePathForWsl("Debian", "C:\\Users\\alice\\repo")).toBe(
      "/mnt/c/Users/alice/repo",
    );
    expect(await translatePathForWsl("Debian", "\\\\wsl.localhost\\Debian\\home\\alice")).toBe(
      "/home/alice",
    );
  });
});
