// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

const app = vi.hoisted(() => ({
  keep: vi.fn((_key: string, _info: { name: string }, _make: () => unknown) => undefined),
  release: vi.fn((_key: string) => undefined),
  connected: [] as string[],
}));

vi.mock("@/lib/store/appStore", () => ({
  connectedMachines: () => app.connected,
  focusMachine: vi.fn(() => true),
  getState: () => ({ focus: "local", elsewhere: {}, daemonMachineId: "desk" }),
  keepMachine: app.keep,
  releaseMachine: app.release,
  store: { subscribe: () => () => undefined },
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
  remoteDescriptorFor: () => null,
  remoteStore: {
    getState: () => ({
      user: null,
      machines: [],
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
import { syncMachines } from "./machineSync";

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

beforeEach(() => {
  app.keep.mockClear();
  app.release.mockClear();
  app.connected = ["local"];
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
});
