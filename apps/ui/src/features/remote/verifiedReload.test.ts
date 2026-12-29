// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The computers whose code this device compared are an allowlist kept in
 * storage (`verified.ts`): a reload or a restart keeps it, a computer that is
 * not in it is never used, and a device that ran an older version begins it
 * once from the computers it was already linked to.
 */

const host = vi.hoisted(() => ({
  restarts: 0,
  toasts: [] as { title?: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: () => null,
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: (toast: { title?: string }) => host.toasts.push(toast),
  restartConnection: () => {
    host.restarts += 1;
  },
  navigate: vi.fn(),
  onConnectionReady: () => () => undefined,
  getState: () => ({
    focus: null,
    elsewhere: {},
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
};

const ORION: MachineSummary = {
  ...ATLAS,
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
  scopes: ["view", "approve"],
};

const VERIFIED_KEY = "rein.remote.verified";

function keyB64(byte: number): string {
  return Buffer.alloc(32, byte).toString("base64url");
}

function keyHex(byte: number): string {
  return byte.toString(16).padStart(2, "0").repeat(32);
}

/** Each computer's daemon publishes a key, as a real relay's account answer does. */
function daemon(machine: MachineSummary, byte: number) {
  return {
    id: machine.daemon_device_id,
    kind: "daemon",
    machine_id: machine.id,
    noise_static_public_key: keyB64(byte),
  };
}

/**
 * A relay where this device is linked to `linked`. A claim links its
 * computer at once, before the answer comes back (or is lost).
 */
function fakeRelay(linked: MachineSummary[] = []) {
  const links = [...linked];
  const relay = {
    links,
    client: {
      connectUrl: "http://relay.test",
      device: { id: "phone" },
      claimPairingCode: vi.fn(async (): Promise<unknown> => {
        links.push(ORION);
        return { pairing: PAIRING, machine: ORION, daemon_noise_public_key: keyB64(0xcc) };
      }),
      pairingSas: vi.fn(async () => "1234 5678 9012"),
      me: vi.fn(async () => ({
        user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
        devices: [{ id: "phone" }, daemon(ATLAS, 0xaa), daemon(ORION, 0xcc)],
      })),
      machines: vi.fn(async () => [ATLAS, ORION]),
      linkedMachines: vi.fn(async () => ({ supported: true, machines: [...links] })),
      listPairings: vi.fn(async () => []),
    },
  };
  return relay;
}

/** Loads the store as a fresh start of the app would, signed in with `deviceId`. */
async function startApp(relay: ReturnType<typeof fakeRelay>, deviceId = "phone") {
  const store = await import("./remoteStore");
  const session = await import("./session");
  relay.client.device.id = deviceId;
  store.remoteStore.setState({
    ...store.remoteStore.getState(),
    phase: "signed_in",
    connectUrl: "http://relay.test",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    device: { id: deviceId } as never,
    machines: [ATLAS, ORION],
    linkedMachines: [...relay.links],
    linkedSupported: true,
  });
  session.setConnectClient(relay.client as never);
  return store;
}

function stored(): { deviceId: string | null; machines: Record<string, string> } | null {
  const raw = window.localStorage.getItem(VERIFIED_KEY);
  return raw === null ? null : JSON.parse(raw);
}

beforeEach(() => {
  window.localStorage.clear();
  host.restarts = 0;
  host.toasts = [];
  vi.resetModules();
});

afterEach(() => {
  window.localStorage.clear();
});

describe("a device that ran an older version", () => {
  it("keeps the computers it was already linked to usable: the allowlist begins with them", async () => {
    // Linked to atlas under the old flows; no allowlist was ever stored.
    const relay = fakeRelay([ATLAS]);
    const store = await startApp(relay);

    await store.refresh();
    await vi.waitFor(() => expect(stored()).not.toBeNull());
    expect(stored()).toEqual({ deviceId: "phone", machines: { [ATLAS.id]: keyHex(0xaa) } });

    expect(await store.pickMachine(ATLAS.id)).toBe("connected");
    expect(store.getRemoteState().activeMachineId).toBe(ATLAS.id);
    expect(host.restarts).toBe(1);
  });

  it("begins it only once: a computer linked later is not added on the next start", async () => {
    const relay = fakeRelay([ATLAS]);
    const first = await startApp(relay);
    await first.refresh();
    await vi.waitFor(() => expect(stored()).not.toBeNull());

    // Linked afterwards without a code check (an answer that never came back).
    relay.links.push(ORION);
    vi.resetModules();
    const second = await startApp(relay);
    await second.refresh();

    expect(stored()?.machines).toEqual({ [ATLAS.id]: keyHex(0xaa) });
    expect(await second.pickMachine(ORION.id)).toBe("pairAgain");
    expect(second.getRemoteState().activeMachineId).toBeNull();
  });

  it("sends no claim before the allowlist began, so a typed claim whose answer is lost is never seeded", async () => {
    const relay = fakeRelay([ATLAS]);
    // The relay links orion and the answer is lost on the way back.
    let atClaim: ReturnType<typeof stored> | undefined;
    relay.client.claimPairingCode.mockImplementationOnce(async () => {
      atClaim = stored();
      relay.links.push(ORION);
      throw new TypeError("network");
    });
    const store = await startApp(relay);

    await store.pairByCode("ABCD-EFGH");
    expect(relay.client.claimPairingCode).toHaveBeenCalledOnce();
    // The allowlist began, from the links before the claim, before it was sent.
    expect(atClaim).toEqual({ deviceId: "phone", machines: { [ATLAS.id]: keyHex(0xaa) } });
    expect(store.getRemoteState().sasConfirm).toBeNull();

    // Back online: the relay lists the link, which nothing on this device knows of.
    await store.refresh();
    expect(store.getRemoteState().linkedMachines.map((machine) => machine.id)).toContain(ORION.id);
    expect(await store.pickMachine(ORION.id, { quiet: true })).toBe("pairAgain");
    expect(await store.activateMachine(ORION.id)).toBe(false);
    expect(store.getRemoteState().activeMachineId).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBeNull();
    expect(host.restarts).toBe(0);
    expect(host.toasts.at(-1)?.title).toBe("Compare the code with orion first");
  });

  it("claims nothing when the allowlist cannot begin", async () => {
    const relay = fakeRelay([ATLAS]);
    relay.client.linkedMachines.mockRejectedValueOnce(new TypeError("network"));
    const store = await startApp(relay);

    await store.pairByCode("ABCD-EFGH");

    expect(relay.client.claimPairingCode).not.toHaveBeenCalled();
    expect(stored()).toBeNull();
    expect(store.getRemoteState().error).not.toBeNull();
  });
});

describe("a code check set aside with Not now, then a reload", () => {
  it("leaves its computer blocked: it was never added, so nothing has to be kept", async () => {
    const relay = fakeRelay();
    const before = await startApp(relay);
    await before.pairByCode("ABCD-EFGH");
    before.setAsideCodeCheck();
    expect(before.getRemoteState().sasConfirm).toBeNull();
    expect(stored()?.machines).toEqual({});

    vi.resetModules();
    const after = await startApp(relay);

    expect(await after.pickMachine(ORION.id)).toBe("pairAgain");
    expect(after.getRemoteState().sasConfirm).toBeNull();
    expect(after.getRemoteState().active).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBeNull();
    expect(host.restarts).toBe(0);
  });
});

describe("a code compared with They match", () => {
  it("adds the computer for this device, so it can be picked after a reload", async () => {
    const relay = fakeRelay();
    const before = await startApp(relay);
    await before.pairByCode("ABCD-EFGH");
    void before.confirmPairingSas();
    expect(stored()).toEqual({ deviceId: "phone", machines: { [ORION.id]: keyHex(0xcc) } });
    before.forgetMachine();

    vi.resetModules();
    const after = await startApp(relay);
    expect(await after.pickMachine(ORION.id)).toBe("connected");
  });

  it("counts for that device identity only: a new one compares its code again", async () => {
    const relay = fakeRelay();
    const before = await startApp(relay);
    await before.pairByCode("ABCD-EFGH");
    void before.confirmPairingSas();
    before.forgetMachine();

    vi.resetModules();
    const after = await startApp(relay, "phone-new");

    expect(await after.activateMachine(ORION.id)).toBe(false);
    expect(after.getRemoteState().activeMachineId).toBeNull();
    expect(host.toasts.at(-1)?.title).toBe("Compare the code with orion first");
  });
});

describe("the demo", () => {
  it("never writes the allowlist", async () => {
    window.localStorage.setItem(
      "rein.demo",
      JSON.stringify({ phase: "active", previousConnectUrl: null }),
    );
    const store = await import("./remoteStore");
    store.initializeRemote();

    await store.pairByCode("ABCD-EFGH");
    expect(store.getRemoteState().sasConfirm).not.toBeNull();
    await store.confirmPairingSas();

    expect(stored()).toBeNull();
  });
});
