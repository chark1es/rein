// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The computers of the last account read stand in for the account's until it
 * answers (ADR-297): at every launch, and for as long as there is no network.
 */
const app = vi.hoisted(() => ({
  keep: vi.fn(),
  release: vi.fn(),
  connected: ["local"] as string[],
  front: "local",
  elsewhere: {} as Record<string, { daemonMachineId: string | null }>,
  remote: {
    user: { id: "u_1" } as { id: string } | null,
    device: { id: "d_1" },
    connectUrl: "https://connect.example",
    devices: [] as unknown[],
    machines: [] as unknown[],
    lastSyncAt: null as number | null,
  },
  removed: new Set<string>(),
  links: { linkedSupported: false, linkedMachines: [] as unknown[] },
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: () => null,
  connectedMachines: () => app.connected,
  focusMachine: () => true,
  getState: () => ({ focus: app.front, elsewhere: app.elsewhere, daemonMachineId: "desk" }),
  keepMachine: app.keep,
  onMachineReady: () => () => undefined,
  releaseMachine: app.release,
  store: { subscribe: () => () => undefined },
}));
vi.mock("@/lib/platform/phoneStart", () => ({ hasLocalDaemon: () => true }));
vi.mock("@/lib/client/config", () => ({
  MOCK_ALLOWED: false,
  createLocalClient: () => ({}),
  createMachineClient: (id: string) => ({ id }),
  createMockComputerClient: () => ({}),
  readBootConfig: () => ({ localSecure: false, token: "t" }),
}));
vi.mock("./removedMachines", () => ({
  onRemovedMachinesChange: () => () => undefined,
  removedMachines: () => app.removed,
}));
vi.mock("./remoteStore", () => ({
  // The keys come from the account's devices, as in the real store.
  remoteDescriptorFor: (id: string) => (app.remote.devices.length > 0 ? descriptor(id) : null),
  remoteStore: {
    getState: () => ({
      verified: null,
      ...app.links,
      ...app.remote,
    }),
    subscribe: () => () => undefined,
  },
  remoteUsesFixtures: () => false,
}));

import { forgetRemoteDescriptors, remoteDescriptor } from "./active";
import { syncMachines } from "./machineSync";

function descriptor(id: string) {
  return {
    connectUrl: "https://connect.example",
    machineId: id,
    machineName: id,
    daemonNoiseKey: `key-${id}`,
    addresses: [],
    online: true,
    relay: true,
  };
}

function account(id: string) {
  return {
    id,
    name: id,
    online: true,
    last_seen: null,
    daemon_device_id: `daemon-${id}`,
    hosts: [{ id: `host-${id}`, name: id, kind: "host", distro: null, enabled: true }],
    addresses: [],
    account_trusted: true,
  };
}

const kept = () => app.keep.mock.calls.map(([key]) => key);

/** One launch whose account read lists `ids`. */
function readAccount(ids: string[]): void {
  app.remote.machines = ids.map(account);
  app.remote.devices = [{ id: "d_1" }];
  app.remote.lastSyncAt = 1;
  syncMachines();
}

/** The next launch, before rein-connect answered. */
function relaunch(): void {
  app.remote.machines = [];
  app.remote.devices = [];
  app.remote.lastSyncAt = null;
  app.connected = ["local"];
  app.front = "local";
  forgetRemoteDescriptors();
  app.keep.mockClear();
  app.release.mockClear();
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("rein.local.machine", "desk");
  app.remote.user = { id: "u_1" };
  app.elsewhere = {};
  app.removed = new Set();
  app.links = { linkedSupported: false, linkedMachines: [] };
  relaunch();
});

describe("computers at a launch the account has not answered yet", () => {
  it("keeps every computer of the last read, with the key it had", () => {
    readAccount(["atlas", "orion", "desk"]);
    relaunch();
    syncMachines();
    // Never this desktop's own daemon, which is connected directly.
    expect(kept()).toEqual(["machine:atlas", "machine:orion"]);
    expect(remoteDescriptor("orion")?.daemonNoiseKey).toBe("key-orion");
    expect(app.keep.mock.calls[1]?.[2]()).toEqual({ id: "orion" });

    // Nor lets them go while nothing was read.
    app.connected = ["local", "machine:atlas", "machine:orion"];
    syncMachines();
    expect(app.release).not.toHaveBeenCalled();
  });

  it("lets one go once the account no longer has it, and forgets it", () => {
    readAccount(["atlas", "orion"]);
    relaunch();
    syncMachines();
    app.connected = ["local", "machine:atlas", "machine:orion"];
    readAccount(["atlas"]);
    expect(app.release.mock.calls).toEqual([["machine:orion"]]);
    relaunch();
    syncMachines();
    expect(kept()).toEqual(["machine:atlas"]);
  });

  it("lets the one in front go too once rein-connect no longer links it", () => {
    readAccount(["atlas"]);
    relaunch();
    syncMachines();
    // The person opened it before the account answered.
    app.connected = ["machine:atlas", "local"];
    app.front = "machine:atlas";
    readAccount(["atlas"]);
    expect(app.release).not.toHaveBeenCalled();
    app.links = { linkedSupported: true, linkedMachines: [] };
    readAccount(["atlas"]);
    expect(app.release.mock.calls).toEqual([["machine:atlas"]]);
  });

  it("puts no computer back once another tab signed out, nor clears the next account's", () => {
    readAccount(["atlas"]);
    const key = "rein.remote.computers";
    // The other tab signs out; this one still has the account's list.
    window.localStorage.removeItem(key);
    window.localStorage.setItem("rein.saved.forgotten", "elsewhere");
    readAccount(["atlas", "orion"]);
    expect(window.localStorage.getItem(key)).toBeNull();

    // Somebody else signs in there, and this tab still acts for the first one.
    const theirs = JSON.stringify({
      userId: "u_2",
      deviceId: "d_2",
      connectUrl: "https://connect.example",
      machines: [{ descriptor: descriptor("private"), accountTrusted: true }],
    });
    window.localStorage.setItem(key, theirs);
    readAccount([]);
    relaunch();
    syncMachines();
    expect(window.localStorage.getItem(key)).toBe(theirs);
    expect(kept()).toEqual([]);
  });

  it("decides nothing from a machine list read without the account's devices", () => {
    readAccount(["atlas", "orion"]);
    relaunch();
    app.connected = ["local", "machine:atlas", "machine:orion"];
    // Such a list names no daemon key: every computer would look untrusted.
    app.remote.machines = [account("atlas"), account("orion")];
    app.remote.lastSyncAt = 2;
    syncMachines();
    expect(app.release).not.toHaveBeenCalled();
    relaunch();
    syncMachines();
    expect(kept()).toEqual(["machine:atlas", "machine:orion"]);
  });

  it("keeps none while signed out, or removed here", () => {
    readAccount(["atlas", "orion"]);
    relaunch();
    app.removed = new Set(["orion"]);
    syncMachines();
    expect(kept()).toEqual(["machine:atlas"]);
    app.keep.mockClear();
    app.remote.user = null;
    syncMachines();
    expect(kept()).toEqual([]);
  });
});
