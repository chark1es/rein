// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

const state = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  const app = {
    focus: "local" as string,
    elsewhere: {} as Record<string, { daemonMachineId: string | null }>,
    daemonMachineId: null as string | null,
    connection: { status: "connecting" as "connecting" | "online" | "offline" },
  };
  return {
    listeners,
    app,
    keep: vi.fn(),
    release: vi.fn(),
    focusMachine: vi.fn(() => true),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  clientFor: () => null,
  connectedMachines: () => ["local"],
  focusMachine: state.focusMachine,
  getState: () => state.app,
  keepMachine: state.keep,
  onMachineReady: () => () => undefined,
  releaseMachine: state.release,
  store: {
    subscribe: (listener: () => void) => {
      state.listeners.add(listener);
      return () => state.listeners.delete(listener);
    },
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

vi.mock("./remoteStore", () => ({
  remoteDescriptorFor: (id: string) => ({
    machineId: id,
    machineName: id,
    daemonNoiseKey: `key-${id}`,
    online: true,
  }),
  remoteStore: {
    getState: () => ({
      user: { id: "u-1" },
      machines: [
        {
          id: "m-remote",
          name: "remote-box",
          online: true,
          last_seen: null,
          daemon_device_id: "d-remote",
          hosts: [{ id: "h-1", name: "remote-box", kind: "host", distro: null, enabled: true }],
          addresses: [],
          account_trusted: true,
        },
      ],
      device: { id: "dev-local" },
      verified: null,
      linkedSupported: false,
      linkedMachines: [],
      lastSyncAt: 1,
    }),
    subscribe: () => () => undefined,
  },
  remoteUsesFixtures: () => false,
}));

describe("machineSync ends the own-machine wait on foreground local online transition (ADR-178)", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.resetModules();
  });

  it("connects account machines immediately when local transitions to online with daemonMachineId=null", async () => {
    vi.useFakeTimers();
    const { startMachineSync } = await import("./machineSync");
    startMachineSync();

    // Local is still connecting and has no daemonMachineId -> account machines
    // wait on the 4 s own-machine timer.
    expect(state.keep).not.toHaveBeenCalled();

    // Foreground local daemon answers `hello` online with `daemonMachineId: null`.
    // Focus, elsewhere, and daemonMachineId are all unchanged.
    state.app.connection = { status: "online" };
    for (const listener of state.listeners) listener();
    await vi.advanceTimersByTimeAsync(1);

    // Account machine connects right away without waiting 4 seconds.
    expect(state.keep).toHaveBeenCalledWith(
      "machine:m-remote",
      expect.objectContaining({ name: "remote-box" }),
      expect.any(Function),
    );

    // A tapped alert can now tell a computer this device keeps from one it
    // does not, without waiting (ADR-221).
    const { knownNotKept } = await import("@/lib/store/keptMachines");
    expect(knownNotKept("m-remote")).toBe(false);
    expect(knownNotKept("m-elsewhere")).toBe(true);
  });
});
