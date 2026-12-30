// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

const app = vi.hoisted(() => ({
  keep: vi.fn((_key: string, _info: { name: string }, _make: () => unknown) => undefined),
  release: vi.fn((_key: string) => undefined),
  focus: vi.fn((_key: string) => true),
  front: "local",
  readyListeners: new Set<(key: string) => void>(),
  clients: new Map<string, { name: string }>(),
  connected: [] as string[],
  elsewhere: {} as Record<string, { daemonMachineId: string | null }>,
  remote: {
    user: null as { id: string } | null,
    machines: [] as unknown[],
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (key: string) => app.clients.get(key) ?? null,
  connectedMachines: () => app.connected,
  focusMachine: app.focus,
  getState: () => ({ focus: app.front, elsewhere: app.elsewhere, daemonMachineId: "desk" }),
  keepMachine: app.keep,
  noteSshDaemonKey: () => undefined,
  onMachineReady: (listener: (key: string) => void) => {
    app.readyListeners.add(listener);
    return () => app.readyListeners.delete(listener);
  },
  releaseMachine: app.release,
  store: { subscribe: () => () => undefined },
}));

const revokes = vi.hoisted(() => ({ calls: [] as Array<[string, unknown]> }));

vi.mock("@/features/ssh/sshComputers", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/ssh/sshComputers")>()),
  revokeRetiredSshKeys: async (id: string, client: unknown) => {
    revokes.calls.push([id, client]);
    return true;
  },
}));

vi.mock("@/lib/platform/phoneStart", () => ({ hasLocalDaemon: () => true }));

vi.mock("@/lib/client/config", () => ({
  MOCK_ALLOWED: false,
  createLocalClient: () => ({}),
  createMachineClient: () => ({}),
  createMockComputerClient: () => ({}),
  readBootConfig: () => ({ localSecure: false, token: "t" }),
}));

vi.mock("@/features/ssh/sshClient", () => ({
  createSshClient: (id: string) => ({ id }),
}));

vi.mock("./remoteStore", () => ({
  remoteDescriptorFor: (id: string) =>
    app.remote.user
      ? { machineId: id, machineName: id, daemonNoiseKey: `key-${id}`, online: true }
      : null,
  remoteStore: {
    getState: () => ({
      user: app.remote.user,
      machines: app.remote.machines,
      device: null,
      verified: null,
      linkedSupported: false,
      linkedMachines: [],
      lastSyncAt: null,
    }),
    subscribe: () => () => undefined,
  },
  remoteUsesFixtures: () => false,
}));

import { resetSshComputersForTests } from "@/features/ssh/sshComputers";
import type { SshComputer } from "@/lib/platform/sshShell";
import { machinesOverSsh, startMachineSync, syncMachines, withoutSshTwins } from "./machineSync";

function computer(id: string, patch: Partial<SshComputer> = {}): SshComputer {
  return {
    id,
    target: `me@${id}`,
    label: id,
    daemon_key: "ab".repeat(32),
    port: 52011,
    forward: "up",
    ...patch,
  };
}

const kept = () => app.keep.mock.calls.map(([key]) => key);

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

beforeEach(() => {
  app.keep.mockClear();
  app.release.mockClear();
  app.focus.mockClear();
  app.front = "local";
  app.clients.clear();
  app.connected = ["local"];
  app.elsewhere = {};
  app.remote = { user: null, machines: [] };
  window.localStorage.setItem("rein.local.machine", "desk");
});

describe("computers added over SSH stay connected (ADR-142)", () => {
  it("keeps each one the shell lists, by its own key and name", () => {
    resetSshComputersForTests([computer("0123456789abcdef", { label: "box" })]);
    syncMachines();
    expect(kept()).toContain("ssh:0123456789abcdef");
    const call = app.keep.mock.calls.find(([key]) => key === "ssh:0123456789abcdef");
    expect(call?.[1]).toEqual({ name: "box" });
    expect(call?.[2]()).toEqual({ id: "0123456789abcdef" });
  });

  it("lets one removed here go", () => {
    resetSshComputersForTests([]);
    app.connected = ["local", "ssh:0123456789abcdef"];
    syncMachines();
    expect(app.release).toHaveBeenCalledWith("ssh:0123456789abcdef");
  });

  it("starts a new session when the computer was paired again with a new key", () => {
    resetSshComputersForTests([computer("fedcba9876543210")]);
    syncMachines();
    expect(app.release).not.toHaveBeenCalled();
    resetSshComputersForTests([computer("fedcba9876543210", { daemon_key: "cd".repeat(32) })]);
    syncMachines();
    expect(app.release).toHaveBeenCalledWith("ssh:fedcba9876543210");
  });

  it("shows a computer that is on the account and added over SSH once, as the SSH one", () => {
    app.remote = { user: { id: "u_1" }, machines: [account("m_box"), account("m_other")] };
    resetSshComputersForTests([computer("0123456789abcdef", { label: "box" })]);
    app.connected = ["local", "ssh:0123456789abcdef"];
    // The SSH computer's daemon said hello as the account's m_box.
    app.elsewhere = { "ssh:0123456789abcdef": { daemonMachineId: "m_box" } };
    syncMachines();
    expect(kept()).toContain("ssh:0123456789abcdef");
    expect(kept()).toContain("machine:m_other");
    expect(kept()).not.toContain("machine:m_box");
  });

  it("brings the SSH connection to the front when the account's copy of it is there, and lets that one go", () => {
    app.remote = { user: { id: "u_1" }, machines: [account("m_box")] };
    resetSshComputersForTests([computer("0123456789abcdef", { label: "box" })]);
    // The person was using box through the account, then added it over SSH.
    app.front = "machine:m_box";
    app.connected = ["machine:m_box", "local", "ssh:0123456789abcdef"];
    app.elsewhere = { "ssh:0123456789abcdef": { daemonMachineId: "m_box" } };
    syncMachines();
    expect(app.focus).toHaveBeenCalledWith("ssh:0123456789abcdef");
    expect(app.release).toHaveBeenCalledWith("machine:m_box");
    expect(kept()).not.toContain("machine:m_box");
  });

  it("keeps the account's copy in front while the SSH one cannot come forward", () => {
    app.remote = { user: { id: "u_1" }, machines: [account("m_box")] };
    resetSshComputersForTests([computer("0123456789abcdef", { label: "box" })]);
    app.front = "machine:m_box";
    app.connected = ["machine:m_box", "local", "ssh:0123456789abcdef"];
    app.elsewhere = { "ssh:0123456789abcdef": { daemonMachineId: "m_box" } };
    app.focus.mockReturnValueOnce(false);
    syncMachines();
    expect(app.release).not.toHaveBeenCalledWith("machine:m_box");
  });

  it("lists a computer on the account once in Settings when it is also added over SSH", () => {
    app.connected = ["local", "ssh:0123456789abcdef"];
    app.elsewhere = { "ssh:0123456789abcdef": { daemonMachineId: "m_box" } };
    const state = { focus: "local", elsewhere: app.elsewhere, daemonMachineId: "desk" };
    const over = machinesOverSsh(state as never);
    expect([...over]).toEqual([["m_box", "ssh:0123456789abcdef"]]);
    const machines = [account("m_box"), account("m_other")];
    expect(withoutSshTwins(machines, [...over.keys()].join(",")).map((m) => m.id)).toEqual([
      "m_other",
    ]);
    expect(withoutSshTwins(machines, "")).toBe(machines);
  });
});

describe("a key Pair again replaced is revoked on a later connect (ADR-142)", () => {
  it("asks over each SSH computer's session when it says hello, and over nothing else", () => {
    const box = { name: "box" };
    app.clients.set("ssh:0123456789abcdef", box);
    app.clients.set("machine:m_box", { name: "account" });
    startMachineSync();
    for (const listener of app.readyListeners) {
      listener("ssh:0123456789abcdef");
      listener("machine:m_box");
      listener("local");
    }
    expect(revokes.calls).toEqual([["0123456789abcdef", box]]);
  });
});
