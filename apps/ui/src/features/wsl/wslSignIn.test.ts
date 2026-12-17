// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RemoteState } from "@/features/remote/remoteStore";
import type { ReinClient } from "@/lib/client/client";
import {
  setWslShellForTests,
  type WslShell,
  type WslStatusSnapshot,
} from "@/lib/platform/wslShell";
import type { MachineKey } from "@/lib/store/machines";

const hoisted = vi.hoisted(() => {
  const readyListeners = new Set<(key: MachineKey) => void>();
  const remoteListeners = new Set<() => void>();
  const clients = new Map<MachineKey, ReinClient>();
  let remoteState: RemoteState = {
    phase: "signed_out",
    user: null,
    device: null,
    connectUrl: "https://connect.rein.dev",
    machines: [],
    waiting: [],
    error: null,
  } as unknown as RemoteState;

  const approveDeviceGrant = vi.fn(async (_grantId: string, _userCode: string) => ({
    device: { machine_id: "mach_wsl_1" },
  }));
  const connectProviders = vi.fn(async () => [{ id: "github", device_grant: true }]);
  const refreshMachines = vi.fn(async () => {});
  const loadRelayStatus = vi.fn<
    () => Promise<{
      signed_in: boolean;
      connected: boolean;
      connect_url: string | null;
      user_id: string | null;
      machine_id: string | null;
    } | null>
  >(async () => ({
    signed_in: false,
    connected: false,
    connect_url: null,
    user_id: null,
    machine_id: null,
  }));

  return {
    readyListeners,
    remoteListeners,
    clients,
    getRemoteState: () => remoteState,
    setRemoteState: (next: Partial<RemoteState>) => {
      remoteState = { ...remoteState, ...next };
      for (const listener of [...remoteListeners]) listener();
    },
    emitReady: (key: MachineKey) => {
      for (const listener of [...readyListeners]) listener(key);
    },
    approveDeviceGrant,
    connectProviders,
    refreshMachines,
    loadRelayStatus,
  };
});

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (key: MachineKey | null) => (key ? (hoisted.clients.get(key) ?? null) : null),
  connectedMachines: () => [...hoisted.clients.keys()],
  onMachineReady: (listener: (key: MachineKey) => void) => {
    hoisted.readyListeners.add(listener);
    return () => hoisted.readyListeners.delete(listener);
  },
}));

vi.mock("@/features/remote/remoteStore", () => ({
  shellKind: () => "desktop",
  connectProviders: hoisted.connectProviders,
  refreshMachines: hoisted.refreshMachines,
  remoteStore: {
    getState: () => hoisted.getRemoteState(),
    subscribe: (listener: () => void) => {
      hoisted.remoteListeners.add(listener);
      return () => hoisted.remoteListeners.delete(listener);
    },
  },
}));

vi.mock("@/features/remote/session", () => ({
  currentConnectClient: () => {
    const s = hoisted.getRemoteState();
    if (s.phase !== "signed_in" || !s.user) return null;
    return {
      user: s.user,
      connectUrl: s.connectUrl,
      approveDeviceGrant: hoisted.approveDeviceGrant,
    };
  },
  loadConnectClient: async () => null,
}));

vi.mock("@/features/remote/RelayLinkRow", () => ({
  isUnsupported: () => false,
  loadRelayStatus: hoisted.loadRelayStatus,
}));

import { resetWslAutoSignInForTests, signInWslDaemon, startWslAutoSignIn } from "./wslSignIn";
import { refreshWslState, resetWslStoreForTests } from "./wslStore";

function makeFakeClient(opts: {
  journalId: string | null;
  onRequest?: (body: { type: string }) => Promise<unknown>;
}): ReinClient & { request: ReturnType<typeof vi.fn> } {
  const request = vi.fn(async (body: { type: string }) => {
    if (opts.onRequest) return opts.onRequest(body);
    if (body.type === "start_connect_sign_in") {
      return {
        sign_in: {
          outcome: "started",
          grant_id: "grant_1",
          user_code: "ABCD-1234",
        },
      };
    }
    if (body.type === "cancel_connect_sign_in") {
      return { ok: true };
    }
    return {};
  });
  return {
    connectSignIn: true,
    cursor: () => ({ journalId: opts.journalId, seq: 1 }),
    request,
  } as unknown as ReinClient & { request: ReturnType<typeof vi.fn> };
}

function makeSnapshot(journalId = "jrn_ubuntu_trusted"): WslStatusSnapshot {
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
        name: "Ubuntu",
        isDefault: true,
        running: true,
        wslVersion: 2,
        state: "running",
        verified: true,
        installedVersion: "2.7.0",
        port: 47801,
        systemd: true,
        wsUrl: "ws://127.0.0.1:47801/ws",
        token: "tok-ubuntu",
        journalId,
      },
    ],
  };
}

function installFakeShell(snapshot: WslStatusSnapshot): (next: WslStatusSnapshot) => void {
  let current = snapshot;
  const listeners = new Set<(next: WslStatusSnapshot) => void>();
  const shell: WslShell = {
    state: async () => current,
    installAll: async () => current,
    installDistro: async () => current,
    updateAll: async () => current,
    setWslOnly: async () => current,
    relaunch: async () => undefined,
    translatePath: async (_d, p) => p,
    dismissFallback: async () => current,
    onState: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  setWslShellForTests(shell);
  return (next) => {
    current = next;
    for (const l of [...listeners]) l(next);
  };
}

async function flushMicrotasks(turns = 8): Promise<void> {
  for (let i = 0; i < turns; i += 1) {
    await Promise.resolve();
  }
}

describe("WSL automatic ADR-096 enrolment and identity binding (ADR-179)", () => {
  beforeEach(async () => {
    resetWslAutoSignInForTests();
    resetWslStoreForTests();
    hoisted.clients.clear();
    hoisted.readyListeners.clear();
    hoisted.remoteListeners.clear();
    hoisted.approveDeviceGrant.mockClear();
    hoisted.connectProviders.mockClear();
    hoisted.refreshMachines.mockClear();
    hoisted.loadRelayStatus.mockReset();
    // First call: not signed in yet; second poll call (after approval): signed in!
    let approved = false;
    hoisted.approveDeviceGrant.mockImplementation(async () => {
      approved = true;
      return { device: { machine_id: "mach_wsl_1" } };
    });
    hoisted.loadRelayStatus.mockImplementation(async () =>
      approved
        ? {
            signed_in: true,
            connected: true,
            connect_url: "https://connect.rein.dev",
            user_id: "user_1",
            machine_id: "mach_wsl_1",
          }
        : {
            signed_in: false,
            connected: false,
            connect_url: null,
            user_id: null,
            machine_id: null,
          },
    );
    hoisted.setRemoteState({
      phase: "signed_out",
      user: null,
      device: null,
      connectUrl: "https://connect.rein.dev",
      waiting: [],
    });
    installFakeShell(makeSnapshot("jrn_ubuntu_trusted"));
    await refreshWslState();
  });

  afterEach(() => {
    resetWslAutoSignInForTests();
    resetWslStoreForTests();
    setWslShellForTests(null);
    vi.restoreAllMocks();
  });

  it.each(["running", "update_available"] as const)(
    "enrols an already-ready verified %s client after login",
    async (state) => {
      const snapshot = makeSnapshot();
      for (const entry of snapshot.distros) Object.assign(entry, { state, verified: true });
      installFakeShell(snapshot);
      await refreshWslState();
      const client = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
      hoisted.clients.set("wsl:Ubuntu", client);

      startWslAutoSignIn();
      // Ready while signed out -> zero attempts.
      hoisted.emitReady("wsl:Ubuntu");
      await flushMicrotasks();
      expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();

      // User signs in -> enumerates already-ready WSL clients and enrols automatically.
      hoisted.setRemoteState({
        phase: "signed_in",
        user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
        device: { id: "dev_desktop" } as RemoteState["device"],
        waiting: [],
      });
      await vi.waitFor(() => expect(hoisted.approveDeviceGrant).toHaveBeenCalledTimes(1));
      expect(hoisted.approveDeviceGrant).toHaveBeenCalledWith("grant_1", "ABCD-1234");
    },
  );

  it("refuses an unverified old binary even if its journal matches", async () => {
    const snapshot = makeSnapshot();
    for (const entry of snapshot.distros)
      Object.assign(entry, { state: "update_available", verified: false });
    installFakeShell(snapshot);
    await refreshWslState();
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
    });
    const client = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
    hoisted.clients.set("wsl:Ubuntu", client);
    startWslAutoSignIn();
    hoisted.emitReady("wsl:Ubuntu");
    await flushMicrotasks();
    expect(client.request).not.toHaveBeenCalled();
    expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();
  });

  it("enrols when login happens first and WSL client becomes ready afterwards (login-then-ready)", async () => {
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
      waiting: [],
    });
    startWslAutoSignIn();

    const client = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
    hoisted.clients.set("wsl:Ubuntu", client);
    hoisted.emitReady("wsl:Ubuntu");

    await vi.waitFor(() => expect(hoisted.approveDeviceGrant).toHaveBeenCalledTimes(1));
  });

  it("enrols already-ready WSL clients when startWslAutoSignIn mounts late (installed from Welcome)", async () => {
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
      waiting: [],
    });
    const client = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
    hoisted.clients.set("wsl:Ubuntu", client);

    // Watcher starts AFTER both login and WSL client ready already occurred.
    startWslAutoSignIn();
    await vi.waitFor(() => expect(hoisted.approveDeviceGrant).toHaveBeenCalledTimes(1));
  });

  it("waits while desktop device awaits approval, then enrols on waiting -> approved transition", async () => {
    const client = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
    hoisted.clients.set("wsl:Ubuntu", client);
    startWslAutoSignIn();

    // Signed in, but this desktop device itself is waiting for another device's approval.
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
      waiting: [
        {
          device_id: "dev_desktop",
          device_name: "Windows Desktop",
          created_at: "2026-12-17T00:00:00Z",
        },
      ] as unknown as RemoteState["waiting"],
    });
    await flushMicrotasks();
    expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();

    // Device is approved (`waiting` cleared) -> immediately sweeps and enrols WSL distro!
    hoisted.setRemoteState({ waiting: [] });
    await vi.waitFor(() => expect(hoisted.approveDeviceGrant).toHaveBeenCalledTimes(1));
  });

  it("releases transient attempts so a subsequent ready event retries and succeeds", async () => {
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
      waiting: [],
    });

    // First call rejects (transient daemon/network error -> `RunResult = "transient"`),
    // then succeeds on retry.
    let relayCalls = 0;
    let approved = false;
    hoisted.approveDeviceGrant.mockImplementation(async () => {
      approved = true;
      return { device: { machine_id: "mach_wsl_1" } };
    });
    hoisted.loadRelayStatus.mockImplementation(async () => {
      relayCalls += 1;
      if (relayCalls === 1) throw new Error("temporary daemon timeout");
      return approved
        ? {
            signed_in: true,
            connected: true,
            connect_url: "https://connect.rein.dev",
            user_id: "user_1",
            machine_id: "mach_wsl_1",
          }
        : {
            signed_in: false,
            connected: false,
            connect_url: null,
            user_id: null,
            machine_id: null,
          };
    });

    const client = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
    hoisted.clients.set("wsl:Ubuntu", client);
    startWslAutoSignIn();

    // First attempt hits transient failure (`loadRelayStatus` -> null).
    await vi.waitFor(() => expect(relayCalls).toBe(1));
    await flushMicrotasks();
    expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();

    // Next ready event MUST retry because `"transient"` was released!
    hoisted.emitReady("wsl:Ubuntu");
    await vi.waitFor(() => expect(hoisted.approveDeviceGrant).toHaveBeenCalledTimes(1));
  });

  it("refuses to start or approve a grant when hello.journal_id does not match the probed distro journal", async () => {
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
      waiting: [],
    });
    const impostor = makeFakeClient({ journalId: "jrn_impostor_999" });
    hoisted.clients.set("wsl:Ubuntu", impostor);

    startWslAutoSignIn();
    hoisted.emitReady("wsl:Ubuntu");
    await flushMicrotasks();

    expect(impostor.request).not.toHaveBeenCalled();
    expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();

    const directResult = await signInWslDaemon("wsl:Ubuntu", impostor);
    expect(directResult).toBe("stale");
    expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();
  });

  it("cancels and never approves if the WSL endpoint client is replaced mid-enrolment", async () => {
    hoisted.setRemoteState({
      phase: "signed_in",
      user: { id: "user_1", email: "a@example.com" } as RemoteState["user"],
      device: { id: "dev_desktop" } as RemoteState["device"],
      waiting: [],
    });

    let releaseStart!: (value: unknown) => void;
    const original = makeFakeClient({
      journalId: "jrn_ubuntu_trusted",
      onRequest: async (body) => {
        if (body.type === "start_connect_sign_in") {
          return await new Promise((resolve) => {
            releaseStart = resolve;
          });
        }
        return { ok: true };
      },
    });
    hoisted.clients.set("wsl:Ubuntu", original);

    const pending = signInWslDaemon("wsl:Ubuntu", original);
    await vi.waitFor(() => expect(releaseStart).toBeTypeOf("function"));

    // Replace the client for `wsl:Ubuntu` while `start_connect_sign_in` is in flight!
    const replacement = makeFakeClient({ journalId: "jrn_ubuntu_trusted" });
    hoisted.clients.set("wsl:Ubuntu", replacement);

    releaseStart({
      sign_in: { outcome: "started", grant_id: "grant_stale", user_code: "XXXX-9999" },
    });

    const result = await pending;
    expect(result).toBe("stale");
    expect(hoisted.approveDeviceGrant).not.toHaveBeenCalled();
    expect(original.request).toHaveBeenCalledWith(
      { type: "cancel_connect_sign_in" },
      expect.any(Object),
    );
  });
});
