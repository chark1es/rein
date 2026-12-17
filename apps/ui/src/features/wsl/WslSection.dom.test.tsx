// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import {
  setWslShellForTests,
  type WslShell,
  type WslStatusSnapshot,
} from "@/lib/platform/wslShell";
import { WslFallbackNotice } from "./WslFallbackNotice";
import { WslSection } from "./WslSection";
import { resetWslStoreForTests } from "./wslStore";

beforeAll(async () => {
  await ensureNamespaces(["settings", "shell", "common"]);
});

afterEach(() => {
  cleanup();
  resetWslStoreForTests();
  setWslShellForTests(null);
});

function createShell(initial: WslStatusSnapshot): WslShell {
  let snap = initial;
  const listeners = new Set<(next: WslStatusSnapshot) => void>();
  const emit = (next: WslStatusSnapshot) => {
    snap = next;
    for (const listener of listeners) listener(snap);
  };
  return {
    state: vi.fn(async () => snap),
    installAll: vi.fn(async () => {
      emit({
        ...snap,
        distros: snap.distros.map(({ error: _error, ...d }, i) => ({
          ...d,
          state: "running",
          running: true,
          installedVersion: snap.desktopVersion,
          port: d.port ?? 47801 + i,
        })),
      });
      return snap;
    }),
    installDistro: vi.fn(async (distro) => {
      emit({
        ...snap,
        distros: snap.distros.map((d) => {
          if (d.name !== distro) return d;
          const { error: _error, ...rest } = d;
          return { ...rest, state: "running", running: true, port: d.port ?? 47802 };
        }),
      });
      return snap;
    }),
    updateAll: vi.fn(async () => snap),
    setWslOnly: vi.fn(async (enabled, distro) => {
      emit({
        ...snap,
        wslOnly: enabled,
        wslOnlyDistro: distro,
        restartRequired: true,
        fallbackNotice: enabled ? snap.fallbackNotice : null,
      });
      return snap;
    }),
    relaunch: vi.fn(async () => undefined),
    translatePath: vi.fn(async (_d, p) => p),
    dismissFallback: vi.fn(async () => {
      emit({ ...snap, fallbackNotice: null });
      return snap;
    }),
    onState: vi.fn((listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    }),
  };
}

describe("WslSection", () => {
  it("renders nothing when WSL is unavailable and not configured", async () => {
    setWslShellForTests(
      createShell({
        available: false,
        wslOnly: false,
        wslOnlyDistro: null,
        activePrimaryDistro: null,
        restartRequired: false,
        fallbackNotice: null,
        desktopVersion: "2.7.0",
        distros: [],
      }),
    );
    const { container } = render(<WslSection />);
    await waitFor(() => expect(container.textContent).toBe(""));
  });

  it("keeps Refresh available after a failed distribution listing", async () => {
    const shell = createShell({
      available: false,
      discoveryFailed: true,
      wslOnly: false,
      wslOnlyDistro: null,
      activePrimaryDistro: null,
      restartRequired: false,
      fallbackNotice: null,
      desktopVersion: "2.7.0",
      distros: [],
    });
    setWslShellForTests(shell);
    render(<WslSection />);
    expect((await screen.findByRole("alert")).textContent).toMatch(/retry/i);
    fireEvent.click(screen.getByRole("button", { name: /^Refresh/ }));
    expect(shell.state).toHaveBeenCalledTimes(2);
  });

  it.each([
    ["wsl_legacy_upgrade", /Update rein in this distribution.*service port/],
    ["wsl_bridge_failed", /Could not verify the connection/],
    ["wsl_bridge_timeout", /connection check timed out/],
  ] as const)(
    "explains %s without recommending Bash or an unsafe restart",
    async (error, message) => {
      setWslShellForTests(
        createShell({
          available: true,
          wslOnly: false,
          wslOnlyDistro: null,
          activePrimaryDistro: null,
          restartRequired: false,
          fallbackNotice: null,
          desktopVersion: "2.7.0",
          distros: [
            {
              name: "Ubuntu",
              isDefault: true,
              running: true,
              wslVersion: 2,
              state: "failed",
              systemd: true,
              error,
            },
          ],
        }),
      );
      render(<WslSection />);
      expect(await screen.findByText(message)).toBeTruthy();
      expect(screen.queryByText(/Bash|Restart and update/)).toBeNull();
    },
  );

  it("explains the missing bridge and requires a separate legacy restart action", async () => {
    const shell = createShell({
      available: true,
      discoveryFailed: false,
      wslOnly: true,
      wslOnlyDistro: "Alpine",
      activePrimaryDistro: null,
      restartRequired: false,
      fallbackNotice: {
        kind: "start_failed",
        distro: "Alpine",
        detail: "wsl_bridge_Bash_required",
      },
      desktopVersion: "2.7.0",
      distros: [
        {
          name: "Ubuntu",
          isDefault: true,
          running: true,
          wslVersion: 2,
          state: "update_available",
          systemd: true,
          error: "wsl_confirm_legacy_restart",
        },
      ],
    });
    setWslShellForTests(shell);
    render(<WslSection />);
    expect(await screen.findByText(/Alpine.*Bash/)).toBeTruthy();
    expect(screen.getByText(/harness installs/)).toBeTruthy();
    expect(shell.installDistro).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Restart and update" }));
    await waitFor(() =>
      expect(shell.installDistro).toHaveBeenCalledExactlyOnceWith("Ubuntu", true),
    );
  });

  it("shows distros, lets the user install all, retry failed, and toggle WSL-only", async () => {
    const shell = createShell({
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
          running: false,
          wslVersion: 2,
          state: "not_installed",
          systemd: false,
        },
        {
          name: "Ubuntu",
          isDefault: false,
          running: false,
          wslVersion: 2,
          state: "failed",
          error: "curl missing",
          systemd: false,
        },
      ],
    });
    setWslShellForTests(shell);

    render(<WslSection />);

    expect((await screen.findAllByText("Debian")).length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("Ubuntu")).toBeTruthy();
    expect(screen.getByText(/curl missing/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(shell.installDistro).toHaveBeenCalledWith("Ubuntu"));

    fireEvent.click(screen.getByRole("button", { name: "Install rein in WSL" }));
    await waitFor(() => expect(shell.installAll).toHaveBeenCalledTimes(1));

    const toggle = screen.getByRole("switch", { name: "Use WSL only" });
    fireEvent.click(toggle);
    await waitFor(() => expect(shell.setWslOnly).toHaveBeenCalledWith(true, "Debian"));
    expect(await screen.findByRole("button", { name: "Restart now" })).toBeTruthy();
  });

  it("shows the fallback notice in AppShell and lets the user dismiss it", async () => {
    const shell = createShell({
      available: true,
      wslOnly: true,
      wslOnlyDistro: "Fedora",
      activePrimaryDistro: null,
      restartRequired: false,
      fallbackNotice: { kind: "distro_missing", distro: "Fedora" },
      desktopVersion: "2.7.0",
      distros: [],
    });
    setWslShellForTests(shell);

    render(
      <>
        <WslFallbackNotice />
        <WslSection />
      </>,
    );

    const matches = await screen.findAllByText(/WSL distribution Fedora was not found/);
    expect(matches.length).toBeGreaterThanOrEqual(1);

    const [closeButton] = screen.getAllByRole("button", { name: "Close" });
    expect(closeButton).toBeDefined();
    if (closeButton) fireEvent.click(closeButton);
    await waitFor(() => expect(shell.dismissFallback).toHaveBeenCalledTimes(1));
  });
});
