/**
 * Removing account devices from any signed-in app, and what ends a session
 * (ADR-100).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({
  toasts: [] as { title?: string; description?: string; variant?: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: (toast: { title?: string; description?: string; variant?: string }) =>
    host.toasts.push(toast),
  restartConnection: () => undefined,
  navigate: vi.fn(),
  onConnectionReady: () => () => undefined,
  getState: () => ({
    focus: null,
    elsewhere: {},
    connection: { status: "offline" },
    ui: { route: { kind: "inbox" } },
  }),
}));

import type { ConnectDevice } from "@/gen";
import { setLocalePreference } from "@/lib/i18n";
import { getRemoteState, refresh, remoteStore, revokeDevice } from "./remoteStore";
import { setConnectClient } from "./session";

function device(id: string, kind: ConnectDevice["kind"], extra: Partial<ConnectDevice> = {}) {
  return {
    id,
    kind,
    name: id,
    machine_id: null,
    proof_public_key: `key-${id}`,
    noise_static_public_key: null,
    platform: null,
    created_at: new Date(0).toISOString(),
    last_seen: null,
    revoked_at: null,
    scopes: ["view", "approve", "terminal", "files"],
    ...extra,
  } satisfies ConnectDevice;
}

const phone = device("phone", "mobile");
const computer = device("daemon", "daemon", { name: "STUDIO-PC", machine_id: "machine-1" });
const app = device("app", "desktop", { host_machine_id: "machine-1" });

function relayError(code: string, status: number, hint: string | null = null) {
  return Object.assign(new Error(`relay said ${code}`), { code, status, hint });
}

function signedInPhone(client: Record<string, unknown>) {
  setConnectClient({
    connectUrl: "https://relay.test",
    device: phone,
    user: { id: "user-1" },
    ...client,
  } as never);
  remoteStore.setState({
    ...remoteStore.getState(),
    phase: "signed_in",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    device: phone,
    devices: [phone, computer, app],
    error: null,
  });
}

beforeEach(() => {
  host.toasts.length = 0;
});

afterEach(async () => {
  setConnectClient(null);
  vi.unstubAllGlobals();
  await setLocalePreference("en");
});

describe("removing a device from the phone", () => {
  it("goes to rein-connect with the phone's own session, and takes the computer's app with it", async () => {
    const revoke = vi.fn(async () => undefined);
    signedInPhone({ revokeDevice: revoke });

    const pending = revokeDevice("daemon");
    // Both of the computer's credentials leave the list at once.
    expect(getRemoteState().devices.map((candidate) => candidate.id)).toEqual(["phone"]);
    await expect(pending).resolves.toBe(true);

    // One account request for the computer; no request to any daemon, which
    // would want `admin` the phone never holds.
    expect(revoke).toHaveBeenCalledTimes(1);
    expect(revoke).toHaveBeenCalledWith("daemon");
    expect(getRemoteState().phase).toBe("signed_in");
  });

  it("never tells a signed-in person to pair again when a relay refuses", async () => {
    // A relay from before ADR-100 still wants `admin`; its hint says to pair
    // the device again.
    signedInPhone({
      revokeDevice: vi.fn(async () => {
        throw relayError(
          "scope_required",
          403,
          "Pair the device again and enable that permission for this machine.",
        );
      }),
    });

    await expect(revokeDevice("daemon")).resolves.toBe(false);

    expect(getRemoteState().devices.map((candidate) => candidate.id)).toEqual([
      "phone",
      "daemon",
      "app",
    ]);
    const toast = host.toasts.at(-1);
    expect(toast?.variant).toBe("error");
    expect(toast?.description).not.toMatch(/pair/i);
    expect(toast?.description).toMatch(/update rein-connect/i);
  });
});

describe("a session at start", () => {
  it("stays signed in when rein-connect can't be reached", async () => {
    signedInPhone({
      me: vi.fn(async () => {
        throw new TypeError("Failed to fetch");
      }),
      machines: vi.fn(async () => []),
      linkedMachines: vi.fn(async () => ({ supported: true, machines: [] })),
      listPairings: vi.fn(async () => []),
    });

    await expect(refresh()).resolves.toBe(false);
    expect(getRemoteState().phase).toBe("signed_in");
    expect(getRemoteState().user).not.toBeNull();
  });

  it("ends only when rein-connect refuses its refresh token for good", async () => {
    vi.stubGlobal("window", {
      location: { origin: "https://app.test", pathname: "/", search: "", hash: "" },
      history: { replaceState: vi.fn() },
      addEventListener: vi.fn(),
    });
    signedInPhone({
      me: vi.fn(async () => {
        throw relayError("invalid_grant", 401);
      }),
      machines: vi.fn(async () => []),
      linkedMachines: vi.fn(async () => ({ supported: true, machines: [] })),
      listPairings: vi.fn(async () => []),
      close: vi.fn(),
    });

    await expect(refresh()).resolves.toBe(false);
    expect(getRemoteState().phase).toBe("signed_out");
    expect(getRemoteState().error).toEqual({ kind: "sessionEnded" });
  });
});

describe("a sign-in the secure storage refused to save", () => {
  it("is said where the account shows, and once as a toast", async () => {
    const { noteSignInNotSaved } = await import("./remoteStore");
    signedInPhone({});
    noteSignInNotSaved();
    noteSignInNotSaved();
    expect(getRemoteState().error).toEqual({ kind: "signInNotSaved" });
    expect(host.toasts.filter((toast) => toast.variant === "error")).toHaveLength(1);
    expect(host.toasts.at(-1)?.title).toMatch(/signed out when you restart/);
  });
});

describe("the save warning beside other account errors", () => {
  it("never hides an error that ended the session", async () => {
    const { noteSignInNotSaved } = await import("./remoteStore");
    signedInPhone({});
    remoteStore.setState({ ...getRemoteState(), error: { kind: "deviceRemoved" } });
    noteSignInNotSaved();
    expect(getRemoteState().error).toEqual({ kind: "deviceRemoved" });
    remoteStore.setState({ ...getRemoteState(), error: { kind: "sessionEnded" } });
    noteSignInNotSaved();
    expect(getRemoteState().error).toEqual({ kind: "sessionEnded" });
  });

  it("holds through a successful account read, until a save lands", async () => {
    const { noteSignInNotSaved, noteSignInSaved } = await import("./remoteStore");
    signedInPhone({
      me: vi.fn(async () => ({ user: { id: "user-1" }, devices: [phone] })),
      machines: vi.fn(async () => []),
      linkedMachines: vi.fn(async () => ({ supported: true, machines: [] })),
      listPairings: vi.fn(async () => []),
    });
    noteSignInNotSaved();
    await expect(refresh()).resolves.toBe(true);
    expect(getRemoteState().error).toEqual({ kind: "signInNotSaved" });
    noteSignInSaved();
    expect(getRemoteState().error).toBeNull();
  });

  it("is worded as itself where the account shows its error, not as rein-connect unreachable", async () => {
    const { signedInErrorText } = await import("./remoteError");
    expect(signedInErrorText({ kind: "signInNotSaved" }, "https://relay.test")).toMatch(
      /couldn't save your sign-in/,
    );
    expect(
      signedInErrorText({ kind: "connectStatus", params: { status: 502 } }, "https://relay.test"),
    ).toMatch(/relay\.test/);
  });
});
