// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * Devices signed in to the same rein-connect account reach that account's
 * computers with no code (ADR-097). rein-connect says so per computer
 * (`account_trusted`); the phone then uses the daemon key it publishes, pins
 * it, and follows a new one. A computer without that word keeps the code
 * check, as before.
 */

const host = vi.hoisted(() => ({
  restarts: 0,
  toasts: [] as { title?: string }[],
  /** Computers kept connected behind the one in front. */
  elsewhere: {} as Record<string, unknown>,
  /** Every computer brought to the front. */
  fronted: [] as string[],
  /** The computer in front. */
  focus: null as string | null,
  /** A thread or draft holds the front: a choice waits instead (ADR-134). */
  held: false,
}));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: (key: string) => {
    host.fronted.push(key);
    if (!(key in host.elsewhere)) return false;
    if (!host.held) host.focus = key;
    return true;
  },
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: (toast: { title?: string }) => host.toasts.push(toast),
  restartConnection: () => {
    host.restarts += 1;
  },
  navigate: vi.fn(),
  onConnectionReady: () => () => undefined,
  getState: () => ({
    focus: host.focus,
    elsewhere: host.elsewhere,
    connection: { status: "offline" },
    ui: { route: { kind: "inbox" } },
  }),
}));

import type { MachineSummary, PairingInfo } from "@/gen";

const ATLAS: MachineSummary = {
  id: "machine-1",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: "daemon-1",
  hosts: [],
  addresses: ["relay:http://relay.test"],
  account_trusted: true,
};

/** A computer on a relay that predates account links: no word on trust. */
const { account_trusted: _trusted, ...UNMARKED } = ATLAS;
const ORION: MachineSummary = {
  ...UNMARKED,
  id: "machine-2",
  name: "orion",
  daemon_device_id: "daemon-2",
};

const PAIRING: PairingInfo = {
  id: "pairing-1",
  machine_id: ATLAS.id,
  state: "claimed",
  created_at: new Date(0).toISOString(),
  expires_at: new Date(60_000).toISOString(),
  claimed_by_device_id: "phone",
  scopes: ["view", "approve", "terminal", "files"],
};

const VERIFIED_KEY = "rein.remote.verified";
const ACTIVE_KEY = "rein.remote.active";

function keyB64(byte: number): string {
  return Buffer.alloc(32, byte).toString("base64url");
}

function keyHex(byte: number): string {
  return byte.toString(16).padStart(2, "0").repeat(32);
}

function daemon(machine: MachineSummary, byte: number) {
  return {
    id: machine.daemon_device_id,
    kind: "daemon",
    machine_id: machine.id,
    noise_static_public_key: keyB64(byte),
  };
}

/** A relay where this phone is linked to both computers. */
function fakeRelay() {
  const keys = { [ATLAS.id]: 0xaa, [ORION.id]: 0xcc };
  return {
    keys,
    client: {
      connectUrl: "http://relay.test",
      device: { id: "phone" },
      removeMachine: vi.fn(async () => ({
        machine_id: ATLAS.id,
        revoked_device_ids: [ATLAS.daemon_device_id],
      })),
      claimPairingCode: vi.fn(
        async (): Promise<unknown> => ({
          pairing: PAIRING,
          machine: ATLAS,
          daemon_noise_public_key: keyB64(keys[ATLAS.id] ?? 0),
        }),
      ),
      pairingSas: vi.fn(async () => "1234 5678 9012"),
      me: vi.fn(async () => ({
        user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
        devices: [
          { id: "phone" },
          daemon(ATLAS, keys[ATLAS.id] ?? 0),
          daemon(ORION, keys[ORION.id] ?? 0),
        ],
      })),
      machines: vi.fn(async () => [ATLAS, ORION]),
      linkedMachines: vi.fn(async () => ({ supported: true, machines: [ATLAS, ORION] })),
      listPairings: vi.fn(async () => []),
    },
  };
}

async function startApp(relay: ReturnType<typeof fakeRelay>) {
  const store = await import("./remoteStore");
  const session = await import("./session");
  store.remoteStore.setState({
    ...store.remoteStore.getState(),
    phase: "signed_in",
    connectUrl: "http://relay.test",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    device: { id: "phone" } as never,
    machines: [ATLAS, ORION],
    linkedMachines: [ATLAS, ORION],
    linkedSupported: true,
  });
  session.setConnectClient(relay.client as never);
  return store;
}

function stored(key: string): Record<string, unknown> | null {
  const raw = window.localStorage.getItem(key);
  return raw === null ? null : JSON.parse(raw);
}

beforeEach(() => {
  window.localStorage.clear();
  // The allowlist was begun empty: this phone never compared a code.
  window.localStorage.setItem(VERIFIED_KEY, JSON.stringify({ deviceId: "phone", machines: {} }));
  host.restarts = 0;
  host.toasts = [];
  host.elsewhere = {};
  host.fronted = [];
  host.focus = null;
  host.held = false;
  vi.resetModules();
});

afterEach(() => {
  window.localStorage.clear();
});

describe("a computer the account vouches for", () => {
  it.each(["seeding", "connecting"])(
    "does not restore a removed computer while %s",
    async (stage) => {
      if (stage === "seeding") window.localStorage.clear();
      const relay = fakeRelay();
      const store = await startApp(relay);
      const snapshot = await relay.client.me();
      const response = Promise.withResolvers<typeof snapshot>();
      const started = Promise.withResolvers<void>();
      relay.client.me.mockImplementationOnce(() => {
        started.resolve();
        return response.promise;
      });
      const pick = store.pickMachine(ATLAS.id);
      await started.promise;
      expect(await store.removeMachineFromAccount(ATLAS)).toBe(true);
      expect(store.getRemoteState().busy).toBeNull();
      relay.client.linkedMachines.mockResolvedValue({ supported: true, machines: [ORION] });
      response.resolve(snapshot);
      expect(await pick).toBe("failed");
      expect(store.getRemoteState().activeMachineId).toBeNull();
      expect(stored(ACTIVE_KEY)).toBeNull();
      expect(stored(VERIFIED_KEY)?.machines).not.toHaveProperty(ATLAS.id);
      expect(host.fronted).toEqual([]);
      expect(host.restarts).toBe(0);
    },
  );

  it("is used on a tap, with no code, and its published key is pinned", async () => {
    const store = await startApp(fakeRelay());

    expect(await store.pickMachine(ATLAS.id)).toBe("connected");

    expect(store.getRemoteState().activeMachineId).toBe(ATLAS.id);
    expect(store.getRemoteState().active?.daemonNoiseKey).toBe(keyHex(0xaa));
    expect(stored(ACTIVE_KEY)?.daemonNoiseKey).toBe(keyHex(0xaa));
    expect(stored(VERIFIED_KEY)).toEqual({
      deviceId: "phone",
      machines: { [ATLAS.id]: keyHex(0xaa) },
    });
    expect(store.getRemoteState().sasConfirm).toBeNull();
    expect(host.restarts).toBe(1);
  });

  it("comes to the front at once when it is already connected: rein-connect is not asked again", async () => {
    const relay = fakeRelay();
    const store = await startApp(relay);
    expect(await store.pickMachine(ATLAS.id)).toBe("connected");
    expect(relay.client.me).toHaveBeenCalledTimes(1);

    // Another computer came to the front since; atlas is kept behind it.
    host.elsewhere = { [`machine:${ATLAS.id}`]: {} };
    host.fronted = [];
    store.remoteStore.setState({ ...store.remoteStore.getState(), activeMachineId: null });

    expect(await store.pickMachine(ATLAS.id)).toBe("connected");
    expect(relay.client.me).toHaveBeenCalledTimes(1);
    expect(host.fronted).toEqual([`machine:${ATLAS.id}`]);
    expect(host.restarts).toBe(1);
    expect(store.getRemoteState().activeMachineId).toBe(ATLAS.id);
    expect(store.getRemoteState().active?.daemonNoiseKey).toBe(keyHex(0xaa));
  });

  it("waits behind an open thread without naming itself the one in use yet (ADR-134)", async () => {
    const relay = fakeRelay();
    const store = await startApp(relay);
    expect(await store.pickMachine(ATLAS.id)).toBe("connected");
    // Another computer is in front with a thread open; atlas is kept behind it.
    host.elsewhere = { [`machine:${ATLAS.id}`]: {} };
    host.fronted = [];
    host.held = true;
    store.remoteStore.setState({ ...store.remoteStore.getState(), activeMachineId: null });

    expect(await store.pickMachine(ATLAS.id)).toBe("connected");
    expect(host.fronted).toEqual([`machine:${ATLAS.id}`]);
    // The thread's computer is still the one in use until it is left.
    expect(store.getRemoteState().activeMachineId).toBeNull();
    expect(relay.client.me).toHaveBeenCalledTimes(1);
  });

  it("is still picked by the person: nothing is chosen for them", async () => {
    const store = await startApp(fakeRelay());
    await store.refresh();
    expect(store.getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("ignores old daemon keys when picking and refreshing a reinstalled computer", async () => {
    const relay = fakeRelay();
    const store = await startApp(relay);
    const me = await relay.client.me();
    const old = {
      ...daemon(ATLAS, 0x11),
      id: "old",
      revoked_at: new Date().toISOString(),
    };
    const previous = { ...daemon(ATLAS, 0x22), id: "previous" };
    relay.client.me.mockResolvedValue({ ...me, devices: [old, previous, ...me.devices] });
    expect(await store.pickMachine(ATLAS.id)).toBe("connected");
    expect(stored(ACTIVE_KEY)?.daemonNoiseKey).toBe(keyHex(0xaa));
    relay.client.me.mockResolvedValue({
      ...me,
      devices: [old, previous, daemon(ATLAS, 0xbb), { id: "phone" }],
    });
    await store.refresh();
    expect(stored(VERIFIED_KEY)?.machines).toEqual({ [ATLAS.id]: keyHex(0xbb) });
    expect(store.getRemoteState().active?.daemonNoiseKey).toBe(keyHex(0xbb));
  });

  it("refuses a revoked daemon even when the machine still names it", async () => {
    const relay = fakeRelay();
    const store = await startApp(relay);
    const me = await relay.client.me();
    const revoked = { ...daemon(ATLAS, 0x11), revoked_at: new Date().toISOString() };
    relay.client.me.mockResolvedValue({ ...me, devices: [revoked, { id: "phone" }] });
    expect(await store.pickMachine(ATLAS.id)).toBe("failed");
    expect(stored(ACTIVE_KEY)).toBeNull();
    expect(stored(VERIFIED_KEY)?.machines).toEqual({});
  });

  it("follows a new daemon key the account publishes (the computer signed in again)", async () => {
    const relay = fakeRelay();
    const store = await startApp(relay);
    expect(await store.pickMachine(ATLAS.id)).toBe("connected");

    relay.keys[ATLAS.id] = 0xbb;
    await store.refresh();

    expect(store.getRemoteState().active?.daemonNoiseKey).toBe(keyHex(0xbb));
    expect(stored(ACTIVE_KEY)?.daemonNoiseKey).toBe(keyHex(0xbb));
    expect(stored(VERIFIED_KEY)?.machines).toEqual({ [ATLAS.id]: keyHex(0xbb) });
    expect(host.restarts).toBe(2);
  });

  it("a typed code for it still compares the code: claims are never vouched for", async () => {
    const store = await startApp(fakeRelay());

    expect(await store.pairByCode("ABCD-EFGH")).toBe(false);

    expect(store.getRemoteState().sasConfirm?.active.machineId).toBe(ATLAS.id);
    expect(store.getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
  });
});

describe("a computer on a relay without account links", () => {
  it("keeps the code check: it is not used before its code is compared", async () => {
    const store = await startApp(fakeRelay());

    expect(await store.pickMachine(ORION.id, { quiet: true })).toBe("pairAgain");
    expect(store.getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("keeps its pinned key when another one is published", async () => {
    window.localStorage.setItem(
      VERIFIED_KEY,
      JSON.stringify({ deviceId: "phone", machines: { [ORION.id]: keyHex(0xcc) } }),
    );
    const relay = fakeRelay();
    const store = await startApp(relay);
    expect(await store.pickMachine(ORION.id)).toBe("connected");

    relay.keys[ORION.id] = 0xdd;
    await store.refresh();

    expect(store.getRemoteState().active?.daemonNoiseKey).toBe(keyHex(0xcc));
    expect(host.restarts).toBe(1);
  });

  it("a typed code for it still opens the code check", async () => {
    const relay = fakeRelay();
    relay.client.claimPairingCode.mockResolvedValueOnce({
      pairing: PAIRING,
      machine: ORION,
      daemon_noise_public_key: keyB64(0xcc),
    });
    const store = await startApp(relay);

    expect(await store.pairByCode("ABCD-EFGH")).toBe(false);
    expect(store.getRemoteState().sasConfirm?.active.machineId).toBe(ORION.id);
    expect(store.getRemoteState().activeMachineId).toBeNull();
  });
});
