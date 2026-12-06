// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * A claimed pairing whose code was never compared is a fact kept in storage,
 * beside the computer in use, not a screen state: "Not now" and then a reload
 * (or an app restart) still leave its computer blocked until the code is
 * compared (`unverified.ts`).
 */

const host = vi.hoisted(() => ({
  restarts: 0,
  toasts: [] as { title?: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  pushToast: (toast: { title?: string }) => host.toasts.push(toast),
  restartConnection: () => {
    host.restarts += 1;
  },
  navigate: vi.fn(),
  onConnectionReady: () => () => undefined,
  getState: () => ({ connection: { status: "offline" }, ui: { route: { kind: "inbox" } } }),
}));

import type { MachineSummary, PairingInfo } from "@/gen";

const MACHINE: MachineSummary = {
  id: "machine-1",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: "daemon-1",
  hosts: [],
  addresses: ["relay:http://relay.test"],
};

const PAIRING: PairingInfo = {
  id: "pairing-1",
  machine_id: MACHINE.id,
  state: "claimed",
  created_at: new Date(0).toISOString(),
  expires_at: new Date(60_000).toISOString(),
  claimed_by_device_id: "phone",
  scopes: ["view", "approve"],
};

const PHONE_SAS = "1234 5678 9012";

function keyB64(byte: number): string {
  return Buffer.alloc(32, byte).toString("base64url");
}

function fakeClient() {
  return {
    connectUrl: "http://relay.test",
    device: { id: "phone" },
    claimPairingCode: vi.fn(async () => ({
      pairing: PAIRING,
      machine: MACHINE,
      daemon_noise_public_key: keyB64(0xbb),
    })),
    pairingSas: vi.fn(async () => PHONE_SAS),
    me: vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [
        { id: "phone" },
        {
          id: "daemon-1",
          kind: "daemon",
          machine_id: MACHINE.id,
          noise_static_public_key: keyB64(0xee),
        },
      ],
    })),
    linkedMachines: vi.fn(async () => ({ supported: true, machines: [MACHINE] })),
  };
}

/** Loads the store as a fresh start of the app would, signed in with `deviceId`. */
async function startApp(deviceId = "phone") {
  const store = await import("./remoteStore");
  const session = await import("./session");
  store.remoteStore.setState({
    ...store.remoteStore.getState(),
    phase: "signed_in",
    connectUrl: "http://relay.test",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    device: { id: deviceId } as never,
    machines: [MACHINE],
    // The claim linked this device on the relay: the list says so.
    linkedMachines: [MACHINE],
    linkedSupported: true,
  });
  session.setConnectClient(fakeClient() as never);
  return store;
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

describe("a claim set aside with Not now, then a reload", () => {
  it("still sends a pick of its computer to the code check, saving nothing", async () => {
    const before = await startApp();
    await before.pairByCode("ABCD-EFGH");
    before.setAsideCodeCheck();
    expect(before.getRemoteState().sasConfirm).toBeNull();
    expect(window.localStorage.getItem("rein.remote.unverified")).toContain(MACHINE.id);

    vi.resetModules();
    const after = await startApp();
    expect(after.getRemoteState().unverified[MACHINE.id]).toMatchObject({
      sas: PHONE_SAS,
      setAside: true,
    });

    expect(await after.pickMachine(MACHINE.id)).toBe("codeCheck");
    expect(after.getRemoteState().sasConfirm).toMatchObject({ sas: PHONE_SAS, waiting: false });
    expect(after.getRemoteState().active).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("says the code must be compared first when this device's key changed since", async () => {
    const before = await startApp();
    await before.pairByCode("ABCD-EFGH");
    before.setAsideCodeCheck();

    vi.resetModules();
    const after = await startApp("phone-new");

    expect(await after.activateMachine(MACHINE.id)).toBe(false);
    expect(after.getRemoteState().sasConfirm).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBeNull();
    expect(host.toasts.at(-1)?.title).toBe("Compare the code with atlas first");
  });

  it("is gone once the code is compared, and the computer can be picked after a reload", async () => {
    const before = await startApp();
    await before.pairByCode("ABCD-EFGH");
    void before.confirmPairingSas();
    expect(window.localStorage.getItem("rein.remote.unverified")).toBeNull();
    before.forgetMachine();

    vi.resetModules();
    const after = await startApp();
    expect(after.getRemoteState().unverified).toEqual({});
    expect(await after.pickMachine(MACHINE.id)).toBe("connected");
  });
});
