import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({
  restarts: 0,
  released: [] as string[],
  forgotten: [] as string[],
  toasts: [] as { variant?: string; title?: string; description?: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: () => null,
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: (key: string) => host.released.push(key),
  pushToast: (toast: { title?: string; description?: string }) => host.toasts.push(toast),
  restartConnection: () => {
    host.restarts += 1;
  },
  navigate: vi.fn(),
  getState: () => ({ focus: null, elsewhere: {}, connection: { status: "online" } }),
}));

vi.mock("@/lib/store/cache/instance", async (original) => ({
  ...(await original<typeof import("@/lib/store/cache/instance")>()),
  forgetSavedTarget: async (target: string) => {
    host.forgotten.push(target);
  },
}));

import type { MachineHost, MachineSummary } from "@/gen";
import {
  type HostSwitches,
  hostEnabled,
  machineEnabled,
  mainHost,
  onHostSwitchNews,
  withConnectSwitches,
  withHostEnabled,
} from "@/lib/host-switch";
import { memoryStorage } from "@/lib/platform/storageNamespace";
import { type ActiveRemote, readActiveRemote } from "./active";
import {
  activateMachine,
  applyComputerName,
  getRemoteState,
  refresh,
  refreshMachines,
  remoteStore,
  setHostEnabled,
} from "./remoteStore";
import { isRemovedHere } from "./removedMachines";
import { setConnectClient } from "./session";
import { noteMachineRefused } from "./switchGate";

function hostRow(id: string, name: string, kind: "host" | "wsl", enabled = true): MachineHost {
  return { id, name, kind, distro: kind === "wsl" ? name : null, enabled };
}

const ATLAS: MachineSummary = {
  id: "machine-atlas",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: "daemon-atlas",
  hosts: [hostRow("host-atlas", "atlas", "host"), hostRow("host-ubuntu", "Ubuntu", "wsl")],
  addresses: ["relay:http://relay.test"],
};

const ACTIVE: ActiveRemote = {
  connectUrl: "http://relay.test",
  machineId: ATLAS.id,
  machineName: ATLAS.name,
  daemonNoiseKey: "key",
  addresses: ATLAS.addresses,
  online: true,
  relay: true,
};

function fakeClient(machines: MachineSummary[] = [ATLAS]) {
  return {
    connectUrl: "http://relay.test",
    device: { id: "desktop" },
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    me: vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [{ id: "desktop" }],
    })),
    machines: vi.fn(async () => machines),
    linkedMachines: vi.fn(async () => ({ supported: true, machines })),
    listPairings: vi.fn(async () => []),
    setHostEnabled: vi.fn(async (_machine: string, hostId: string, enabled: boolean) => {
      const row = machines.flatMap((machine) => machine.hosts).find((row) => row.id === hostId);
      return { ...(row as MachineHost), enabled };
    }),
  };
}

function signedIn(connected: boolean) {
  remoteStore.setState({
    ...remoteStore.getState(),
    phase: "signed_in",
    connectUrl: "http://relay.test",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    machines: [ATLAS],
    linkedMachines: [ATLAS],
    linkedSupported: true,
    active: connected ? ACTIVE : null,
    activeMachineId: connected ? ATLAS.id : null,
    busy: null,
    error: null,
  });
}

function stateHost(id: string): MachineHost | undefined {
  return getRemoteState()
    .machines.flatMap((machine) => machine.hosts)
    .find((row) => row.id === id);
}

beforeEach(() => {
  host.restarts = 0;
  host.toasts = [];
  host.released = [];
  host.forgotten = [];
});

afterEach(() => {
  setConnectClient(null);
});

describe("host switch helpers", () => {
  it("reads a host from an older server as on", () => {
    expect(hostEnabled({})).toBe(true);
    expect(hostEnabled({ enabled: false })).toBe(false);
  });

  it("finds the daemon's own host, inside WSL too", () => {
    expect(mainHost(ATLAS)?.id).toBe("host-atlas");
    const insideWsl = { hosts: [hostRow("d", "Debian", "wsl"), hostRow("u", "Ubuntu", "wsl")] };
    expect(mainHost(insideWsl)?.id).toBe("d");
    expect(machineEnabled({ hosts: [] })).toBe(true);
  });

  it("only the main host decides whether a machine can be reached", () => {
    expect(machineEnabled(withHostEnabled(ATLAS, "host-ubuntu", false))).toBe(true);
    expect(machineEnabled(withHostEnabled(ATLAS, "host-atlas", false))).toBe(false);
    // Switching one host leaves the others as they were.
    const off = withHostEnabled(ATLAS, "host-atlas", false);
    expect(off.hosts.find((row) => row.id === "host-ubuntu")?.enabled).toBe(true);
  });
});

describe("switching a host", () => {
  it("moves at once and keeps the answer Connect saved", async () => {
    signedIn(false);
    const client = fakeClient();
    setConnectClient(client as never);

    const pending = setHostEnabled(ATLAS.id, "host-ubuntu", false);
    expect(stateHost("host-ubuntu")?.enabled).toBe(false);
    expect(await pending).toBe(true);

    expect(client.setHostEnabled).toHaveBeenCalledWith(ATLAS.id, "host-ubuntu", false);
    expect(stateHost("host-ubuntu")?.enabled).toBe(false);
    expect(stateHost("host-atlas")?.enabled).toBe(true);
    expect(host.restarts).toBe(0);
  });

  it("moves back with a toast when Connect refuses", async () => {
    signedIn(false);
    const client = fakeClient();
    client.setHostEnabled = vi.fn(async () => {
      throw Object.assign(new Error("the machine has no such host"), {
        code: "host_not_found",
        status: 404,
      });
    });
    setConnectClient(client as never);

    const saved = await setHostEnabled(ATLAS.id, "host-ubuntu", false);

    expect(saved).toBe(false);
    expect(stateHost("host-ubuntu")?.enabled).toBe(true);
    expect(host.toasts.at(-1)).toMatchObject({
      variant: "error",
      title: "Couldn’t disable Ubuntu.",
      description: "the machine has no such host",
    });
  });

  it("disconnects from the machine whose main host was switched off", async () => {
    signedIn(true);
    setConnectClient(fakeClient() as never);

    expect(await setHostEnabled(ATLAS.id, "host-atlas", false)).toBe(true);

    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.released).toEqual([`machine:${ATLAS.id}`]);
    expect(host.toasts.at(-1)?.title).toBe("atlas is disabled, so rein disconnected from it.");
  });

  it("stays connected when only a distro is switched off", async () => {
    signedIn(true);
    setConnectClient(fakeClient() as never);

    await setHostEnabled(ATLAS.id, "host-ubuntu", false);

    expect(getRemoteState().activeMachineId).toBe(ATLAS.id);
    expect(host.restarts).toBe(0);
  });
});

describe("a host switched off elsewhere", () => {
  it("refuses to connect to a machine whose main host is off", async () => {
    signedIn(false);
    remoteStore.setState({
      ...remoteStore.getState(),
      machines: [withHostEnabled(ATLAS, "host-atlas", false)],
    });
    const client = fakeClient();
    setConnectClient(client as never);

    expect(await activateMachine(ATLAS.id)).toBe(false);

    expect(getRemoteState().activeMachineId).toBeNull();
    expect(client.me).not.toHaveBeenCalled();
    expect(host.restarts).toBe(0);
    expect(host.toasts.at(-1)?.title).toBe(
      "atlas is disabled. Enable it in Settings → Hosts & devices to connect.",
    );
  });

  it("disconnects when another device switched off the connected machine", async () => {
    signedIn(true);
    setConnectClient(fakeClient([withHostEnabled(ATLAS, "host-atlas", false)]) as never);

    expect(await refreshMachines()).toBe(true);

    expect(stateHost("host-atlas")?.enabled).toBe(false);
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.released).toEqual([`machine:${ATLAS.id}`]);
    // Switched off, not removed: nothing kept of it goes, and it may come back.
    expect(host.forgotten).toEqual([]);
    expect(isRemovedHere(ATLAS.id)).toBe(false);
  });

  it("leaves another tab's computer alone when this one's is switched off", async () => {
    signedIn(true);
    vi.stubGlobal("window", { localStorage: memoryStorage() });
    // As another tab leaves it: this one is not told, and stays on its own.
    window.localStorage.setItem(
      "rein.remote.active",
      JSON.stringify({ ...ACTIVE, machineId: "machine-other" }),
    );
    // That computer moved to another address, which is that tab's to follow.
    const other = { ...ATLAS, id: "machine-other", addresses: ["10.0.0.9:47800"] };
    try {
      const off = withHostEnabled(ATLAS, "host-atlas", false);
      setConnectClient(fakeClient([off, other]) as never);
      expect(await refreshMachines()).toBe(true);
      expect(host.released).toEqual([`machine:${ATLAS.id}`]);
      expect(readActiveRemote()?.machineId).toBe("machine-other");
      expect(getRemoteState().activeMachineId).toBeNull();
      expect(host.forgotten).toEqual([]);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("leaves another tab's computer alone while it uses this device's own", async () => {
    signedIn(false);
    vi.stubGlobal("window", { localStorage: memoryStorage() });
    const record = JSON.stringify(ACTIVE);
    window.localStorage.setItem("rein.remote.active", record);
    try {
      setConnectClient(fakeClient([{ ...ATLAS, addresses: ["10.0.0.9:47800"] }]) as never);
      expect(await refreshMachines()).toBe(true);
      applyComputerName(ATLAS.id, "atlas two");
      expect(getRemoteState().active).toBeNull();
      expect(getRemoteState().activeMachineId).toBeNull();
      expect(window.localStorage.getItem("rein.remote.active")).toBe(record);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("does not resume a saved machine that was switched off", async () => {
    signedIn(true);
    setConnectClient(fakeClient([withHostEnabled(ATLAS, "host-atlas", false)]) as never);

    expect(await refresh()).toBe(true);

    expect(getRemoteState().active).toBeNull();
    expect(host.released).toEqual([`machine:${ATLAS.id}`]);
  });

  it("keeps a switch this device just flipped while Connect has not answered", async () => {
    signedIn(false);
    const client = fakeClient();
    let answer: (row: MachineHost) => void = () => undefined;
    client.setHostEnabled = vi.fn(
      () =>
        new Promise<MachineHost>((resolve) => {
          answer = resolve;
        }),
    );
    setConnectClient(client as never);

    const pending = setHostEnabled(ATLAS.id, "host-ubuntu", false);
    // A background read that started before the change answers first.
    await refreshMachines();
    expect(stateHost("host-ubuntu")?.enabled).toBe(false);

    answer(hostRow("host-ubuntu", "Ubuntu", "wsl", false));
    expect(await pending).toBe(true);
    expect(stateHost("host-ubuntu")?.enabled).toBe(false);
  });
});

/** A promise this test settles by hand. */
function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  let reject: (error: unknown) => void = () => undefined;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

async function settle(): Promise<void> {
  for (let index = 0; index < 20; index += 1) await Promise.resolve();
}

describe("overlapping machine reads", () => {
  it("a read that started before a switch cannot undo it when it answers last", async () => {
    signedIn(false);
    const client = fakeClient();
    const early = deferred<MachineSummary[]>();
    client.machines = vi.fn(() => early.promise);
    setConnectClient(client as never);

    const reading = refreshMachines();
    await settle();
    expect(client.machines).toHaveBeenCalledTimes(1);

    expect(await setHostEnabled(ATLAS.id, "host-ubuntu", false)).toBe(true);
    // Connect answers the read with the list from before the switch.
    early.resolve([ATLAS]);
    await reading;

    expect(stateHost("host-ubuntu")?.enabled).toBe(false);
  });

  it("an older read never overwrites a newer one", async () => {
    signedIn(false);
    const client = fakeClient();
    const older = deferred<MachineSummary[]>();
    client.machines = vi
      .fn()
      .mockImplementationOnce(() => older.promise)
      // Another device switched the distro off in between.
      .mockImplementationOnce(async () => [withHostEnabled(ATLAS, "host-ubuntu", false)]);
    setConnectClient(client as never);

    const first = refreshMachines();
    await settle();
    await refreshMachines();
    expect(stateHost("host-ubuntu")?.enabled).toBe(false);

    older.resolve([ATLAS]);
    await first;
    expect(stateHost("host-ubuntu")?.enabled).toBe(false);
  });
});

describe("disconnecting on a switch", () => {
  it("waits for Connect to confirm, and a refused switch never cost the session", async () => {
    signedIn(true);
    const client = fakeClient();
    const saving = deferred<MachineHost>();
    client.setHostEnabled = vi.fn(() => saving.promise);
    setConnectClient(client as never);

    const pending = setHostEnabled(ATLAS.id, "host-atlas", false);
    // A background read lands while the change is in flight.
    await refreshMachines();
    expect(stateHost("host-atlas")?.enabled).toBe(false);
    expect(getRemoteState().activeMachineId).toBe(ATLAS.id);
    expect(host.restarts).toBe(0);

    saving.reject(Object.assign(new Error("relay down"), { status: 503 }));
    expect(await pending).toBe(false);

    expect(stateHost("host-atlas")?.enabled).toBe(true);
    expect(getRemoteState().activeMachineId).toBe(ATLAS.id);
    expect(host.restarts).toBe(0);
  });

  it("leaves a saved machine the transport refused to dial", () => {
    signedIn(true);

    noteMachineRefused(ATLAS.id);

    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.released).toEqual([`machine:${ATLAS.id}`]);
    expect(host.toasts.at(-1)?.title).toBe("atlas is disabled, so rein disconnected from it.");
  });
});

describe("the daemon's host list", () => {
  it("hears Connect's switches at once and is re-read after a saved switch", async () => {
    signedIn(false);
    setConnectClient(fakeClient() as never);
    const switches: Record<string, HostSwitches>[] = [];
    let stale = 0;
    const stop = onHostSwitchNews((news) => {
      if (news.kind === "switches") switches.push(news.switches);
      else stale += 1;
    });
    try {
      const saved = setHostEnabled(ATLAS.id, "host-ubuntu", false);
      // The optimistic switch already reaches the pickers.
      expect(switches.at(-1)?.[ATLAS.id]).toEqual({ "host:atlas": true, "wsl:Ubuntu": false });
      expect(stale).toBe(0);

      expect(await saved).toBe(true);
      expect(stale).toBe(1);
    } finally {
      stop();
    }
  });

  it("hides a host Connect switched off even while the daemon still offers it", () => {
    const daemon = [
      {
        host_id: "host_atlas",
        name: "atlas",
        platform: "linux",
        online: true,
        last_seen: "2026-12-01T00:00:00Z",
        harnesses: [],
        latency_ms: null,
        path: null,
        enabled: true,
      },
      {
        host_id: "host_wsl_ubuntu",
        name: "Ubuntu",
        platform: "wsl:Ubuntu",
        online: true,
        last_seen: "2026-12-01T00:00:00Z",
        harnesses: [],
        latency_ms: null,
        path: null,
        enabled: true,
      },
    ];
    const off = withConnectSwitches(daemon, { "host:atlas": true, "wsl:Ubuntu": false });
    expect(off.host_wsl_ubuntu?.enabled).toBe(false);
    expect(off.host_atlas?.enabled).toBe(true);

    // Switched back on: Connect's answer wins over a daemon that has not
    // caught up, and a host Connect does not name keeps the daemon's answer.
    const back = withConnectSwitches(
      daemon.map((row) => ({ ...row, enabled: false })),
      { "wsl:Ubuntu": true },
    );
    expect(back.host_wsl_ubuntu?.enabled).toBe(true);
    expect(back.host_atlas?.enabled).toBe(false);
    // A distro named like the main host is a different host.
    expect(withConnectSwitches(daemon, { "wsl:atlas": false }).host_atlas?.enabled).toBe(true);
  });
});
