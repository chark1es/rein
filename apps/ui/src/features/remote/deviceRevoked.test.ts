import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * A device whose key connect revoked must get a new key and sign back in.
 * Connect answers `device_revoked` for the old key at sign-in start, at
 * completion, and on any authenticated request.
 */

const keys = vi.hoisted(() => ({
  // Which identity this device holds; every rotation moves to the next one.
  generation: 0,
  rotations: [] as string[][],
}));

const flow = vi.hoisted(() => ({
  startLogin: [] as string[],
  startDeviceGrant: [] as string[],
  complete: null as null | (() => Promise<unknown>),
  poll: null as null | (() => Promise<unknown>),
}));

function revokedError(): Error & { code: string; hint: null } {
  return Object.assign(new Error("device was revoked; register a new key"), {
    code: "device_revoked",
    hint: null,
  });
}

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: vi.fn(),
  navigate: vi.fn(),
  getState: () => ({ focus: null, elsewhere: {}, connection: { status: "offline" } }),
  restartConnection: vi.fn(),
}));

vi.mock("@/lib/client/secure", async (original) => ({
  ...(await original<typeof import("@/lib/client/secure")>()),
  rotateDeviceIdentity: vi.fn(async (machineIds: readonly string[] = []) => {
    keys.generation += 1;
    keys.rotations.push([...machineIds]);
    return `identity-${keys.generation}`;
  }),
}));

vi.mock("./connect", async (original) => ({
  ...(await original<typeof import("./connect")>()),
  deviceRegistration: vi.fn(async (kind: string, name: string) => ({
    name,
    kind,
    proof_public_key: `proof-${keys.generation}`,
    noise_static_public_key: `noise-${keys.generation}`,
    platform: "linux",
    machine_name: null,
  })),
  readCredentials: vi.fn(async () => null),
  clearCredentials: vi.fn(async () => undefined),
  startLogin: vi.fn(
    async (
      _url: string,
      _provider: string,
      _redirect: string,
      device: { proof_public_key: string },
    ) => {
      flow.startLogin.push(device.proof_public_key);
      if (device.proof_public_key === "proof-0") throw revokedError();
      return { provider: "orbit", authorize_url: "https://id.example/authorize", state: "s1" };
    },
  ),
  startDeviceGrant: vi.fn(
    async (_url: string, _provider: string, device: { proof_public_key: string }) => {
      flow.startDeviceGrant.push(device.proof_public_key);
      if (device.proof_public_key === "proof-0") throw revokedError();
      return {
        grant_id: "grant_1",
        user_code: "ABCD-EFGH",
        verification_uri: "https://id.example/device",
        verification_uri_complete: null,
        expires_in: 600,
        interval: 1,
      };
    },
  ),
  completeLogin: vi.fn(() => flow.complete?.()),
  pollDeviceGrant: vi.fn(() => flow.poll?.()),
}));

import { remoteErrorText, toRemoteError } from "./remoteError";
import {
  getRemoteState,
  initializeRemote,
  refresh,
  remoteStore,
  removeMachineFromAccount,
  revokeDevice,
  signIn,
  signInWithDeviceCode,
} from "./remoteStore";
import { setConnectClient } from "./session";
import { addVerified, verifiedMachines } from "./verified";

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key) => map.get(key) ?? null,
    key: (index) => [...map.keys()][index] ?? null,
    removeItem: (key) => {
      map.delete(key);
    },
    setItem: (key, value) => {
      map.set(key, value);
    },
  };
}

const assign = vi.fn();

function stubWindow(path = "/", search = "") {
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    sessionStorage: memoryStorage(),
    location: { origin: "https://app.test", pathname: path, search, assign, replace: vi.fn() },
    history: { replaceState: vi.fn() },
    addEventListener: vi.fn(),
  });
}

beforeEach(() => {
  keys.generation = 0;
  keys.rotations = [];
  flow.startLogin = [];
  flow.startDeviceGrant = [];
  flow.complete = null;
  flow.poll = null;
  assign.mockReset();
  stubWindow();
  remoteStore.setState({
    ...remoteStore.getState(),
    phase: "signed_out",
    connectUrl: "https://relay.test",
    user: null,
    device: null,
    machines: [],
    linkedMachines: [],
    login: null,
    busy: null,
    error: null,
  });
});

afterEach(() => {
  setConnectClient(null);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("sign-in with a revoked key", () => {
  it("replaces the key and starts again without telling the person", async () => {
    await signIn("orbit");

    expect(flow.startLogin).toEqual(["proof-0", "proof-1"]);
    expect(keys.rotations).toHaveLength(1);
    expect(assign).toHaveBeenCalledWith("https://id.example/authorize");
    expect(getRemoteState().error).toBeNull();
  });

  it("does the same for a device code", async () => {
    vi.useFakeTimers();
    flow.poll = () => new Promise(() => {});

    const login = await signInWithDeviceCode("orbit");

    expect(flow.startDeviceGrant).toEqual(["proof-0", "proof-1"]);
    expect(keys.rotations).toHaveLength(1);
    expect(login?.userCode).toBe("ABCD-EFGH");
    expect(getRemoteState().error).toBeNull();
  });

  it("tries only once more when the new key is refused too", async () => {
    // Something other than this key is wrong; a loop of new keys would not
    // fix it, so the second refusal is shown.
    const { startLogin } = await import("./connect");
    const refuse = async () => {
      flow.startLogin.push("refused");
      throw revokedError();
    };
    vi.mocked(startLogin).mockImplementationOnce(refuse).mockImplementationOnce(refuse);

    await signIn("orbit");

    expect(flow.startLogin).toEqual(["refused", "refused"]);
    expect(getRemoteState().phase).toBe("error");
    expect(assign).not.toHaveBeenCalled();
  });
});

describe("revoked between start and completion", () => {
  it("replaces the key and asks the person to sign in again", async () => {
    keys.generation = 1;
    stubWindow("/auth/callback", "?code=c1&state=s1");
    window.sessionStorage.setItem(
      "rein.remote.pending-login",
      JSON.stringify({
        provider: "orbit",
        state: "s1",
        redirectUri: "https://app.test/auth/callback",
        connectUrl: "https://relay.test",
        returnTo: "/",
      }),
    );
    flow.complete = () => Promise.reject(revokedError());

    initializeRemote();
    await vi.waitFor(() => expect(getRemoteState().error).not.toBeNull());

    expect(keys.rotations).toHaveLength(1);
    expect(getRemoteState().phase).toBe("signed_out");
    expect(getRemoteState().error).toEqual({ kind: "revokedDuringSignIn" });
    expect(remoteErrorText({ kind: "revokedDuringSignIn" })).toContain("sign in again");
    expect(window.sessionStorage.getItem("rein.remote.pending-login")).toBeNull();
  });

  it("does the same when a device code is approved for a revoked key", async () => {
    vi.useFakeTimers();
    keys.generation = 1;
    flow.poll = () => Promise.reject(revokedError());

    await signInWithDeviceCode("orbit");
    await vi.advanceTimersByTimeAsync(1_000);

    expect(keys.rotations).toHaveLength(1);
    expect(getRemoteState()).toMatchObject({
      phase: "signed_out",
      login: null,
      error: { kind: "revokedDuringSignIn" },
    });
  });

  it("does not promise a new key it failed to store", async () => {
    vi.useFakeTimers();
    keys.generation = 1;
    flow.poll = () => Promise.reject(revokedError());
    const { rotateDeviceIdentity } = await import("@/lib/client/secure");
    vi.mocked(rotateDeviceIdentity).mockRejectedValueOnce(new Error("keychain locked"));

    await signInWithDeviceCode("orbit");
    await vi.advanceTimersByTimeAsync(1_000);

    expect(getRemoteState()).toMatchObject({
      phase: "signed_out",
      error: { kind: "deviceRemoved" },
    });
  });
});

describe("revoking this device", () => {
  it("signs out and replaces the key", async () => {
    remoteStore.setState({
      ...remoteStore.getState(),
      phase: "signed_in",
      device: { id: "self" } as never,
      devices: [{ id: "self" } as never],
      machines: [{ id: "mac_1", hosts: [] } as never],
    });
    setConnectClient({
      revokeDevice: vi.fn(async () => undefined),
      revokeSession: vi.fn(async () => undefined),
    } as never);

    expect(await revokeDevice("self")).toBe(true);

    expect(getRemoteState().phase).toBe("signed_out");
    expect(keys.rotations).toEqual([["mac_1"]]);
  });

  it("empties the allowlist, still begun: connect dropped every link", async () => {
    remoteStore.setState({
      ...remoteStore.getState(),
      phase: "signed_in",
      device: { id: "self" } as never,
      devices: [{ id: "self" } as never],
    });
    addVerified("self", "mac_1", "aa".repeat(32));
    expect(getRemoteState().verified?.machines.mac_1).toBe("aa".repeat(32));
    setConnectClient({
      revokeDevice: vi.fn(async () => undefined),
      revokeSession: vi.fn(async () => undefined),
    } as never);

    expect(await revokeDevice("self")).toBe(true);

    expect(getRemoteState().verified).toEqual({ deviceId: null, machines: {} });
    expect(verifiedMachines()).toEqual({ deviceId: null, machines: {} });
    expect(JSON.parse(window.localStorage.getItem("rein.remote.verified") ?? "null")).toEqual({
      deviceId: null,
      machines: {},
    });
  });

  it("signs out a newly linked desktop before its device row has refreshed", async () => {
    const machine = {
      id: "mac_1",
      name: "atlas",
      daemon_device_id: "daemon",
      hosts: [],
      addresses: [],
      online: true,
      last_seen: null,
    };
    const device = { id: "self", kind: "desktop", host_machine_id: null } as const;
    remoteStore.setState({
      ...remoteStore.getState(),
      phase: "signed_in",
      device: device as never,
      devices: [device as never],
      machines: [machine],
    });
    setConnectClient({
      removeMachine: vi.fn(async () => ({
        machine_id: machine.id,
        revoked_device_ids: ["daemon", "self"],
      })),
      revokeSession: vi.fn(async () => undefined),
    } as never);
    expect(await removeMachineFromAccount(machine)).toBe(true);
    expect(getRemoteState().phase).toBe("signed_out");
    expect(keys.rotations).toEqual([["mac_1"]]);
  });

  it("keeps the key when another device is revoked", async () => {
    remoteStore.setState({
      ...remoteStore.getState(),
      phase: "signed_in",
      device: { id: "self" } as never,
      devices: [{ id: "self" } as never, { id: "other" } as never],
    });
    setConnectClient({ revokeDevice: vi.fn(async () => undefined) } as never);

    expect(await revokeDevice("other")).toBe(true);

    expect(getRemoteState().phase).toBe("signed_in");
    expect(keys.rotations).toEqual([]);
  });
});

describe("revoked from another device", () => {
  it("signs out, replaces the key and says why", async () => {
    const { ConnectClient } = await import("./connect");
    const client = new ConnectClient({
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: { id: "self" } as never,
      tokens: {
        access_token: ["access", "token"].join("-"),
        refresh_token: ["refresh", "token"].join("-"),
        expires_in: 3_600,
        token_type: "Bearer",
      },
      expires_at: Date.now() + 3_600_000,
    });
    // The proof is signed in wasm; this test only needs the request to go out.
    vi.spyOn(client as never, "proof").mockResolvedValue({
      proof: "p",
      timestamp: "0",
      nonce: "n",
    } as never);
    setConnectClient(client);
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/v1/auth/logout")) return new Response(null, { status: 204 });
      return new Response(
        JSON.stringify({ code: "device_revoked", message: "device was revoked" }),
        {
          status: 401,
        },
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    await expect(client.me()).rejects.toMatchObject({ code: "device_revoked" });
    await vi.waitFor(() => expect(getRemoteState().error).toEqual({ kind: "deviceRemoved" }));

    expect(getRemoteState().phase).toBe("signed_out");
    expect(keys.rotations).toHaveLength(1);
    // A revoked device's refresh token is revoked with it; no refresh is tried.
    expect(fetchMock.mock.calls.some(([input]) => String(input).endsWith("/v1/auth/refresh"))).toBe(
      false,
    );
  });

  it("treats a refresh refused as revoked the same way", async () => {
    const { ConnectClient } = await import("./connect");
    const client = new ConnectClient({
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: { id: "self" } as never,
      tokens: {
        access_token: ["access", "token"].join("-"),
        refresh_token: ["refresh", "token"].join("-"),
        expires_in: 3_600,
        token_type: "Bearer",
      },
      expires_at: Date.now() + 3_600_000,
    });
    vi.spyOn(client as never, "proof").mockResolvedValue({
      proof: "p",
      timestamp: "0",
      nonce: "n",
    } as never);
    setConnectClient(client);
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/v1/auth/logout")) return new Response(null, { status: 204 });
        if (url.endsWith("/v1/auth/refresh")) {
          return new Response(JSON.stringify({ code: "device_revoked", message: "revoked" }), {
            status: 401,
          });
        }
        // An older relay that still says the session was revoked.
        return new Response(JSON.stringify({ code: "session_revoked", message: "revoked" }), {
          status: 401,
        });
      }),
    );

    await expect(client.me()).rejects.toMatchObject({ code: "device_revoked" });
    await vi.waitFor(() => expect(getRemoteState().error).toEqual({ kind: "deviceRemoved" }));
    expect(keys.rotations).toHaveLength(1);
  });

  it("ignores a revocation reported by a client that already signed out", async () => {
    const { ConnectClient } = await import("./connect");
    const stale = new ConnectClient({
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: { id: "self" } as never,
      tokens: {
        access_token: ["access", "token"].join("-"),
        refresh_token: ["refresh", "token"].join("-"),
        expires_in: 3_600,
        token_type: "Bearer",
      },
      expires_at: Date.now() + 3_600_000,
    });
    vi.spyOn(stale as never, "proof").mockResolvedValue({
      proof: "p",
      timestamp: "0",
      nonce: "n",
    } as never);
    setConnectClient(null);
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(JSON.stringify({ code: "device_revoked", message: "revoked" }), {
            status: 401,
          }),
      ),
    );

    await expect(stale.me()).rejects.toMatchObject({ code: "device_revoked" });
    await Promise.resolve();
    expect(keys.rotations).toEqual([]);
  });
});

describe("revoked while the store refreshes", () => {
  async function signedInClient() {
    const { ConnectClient } = await import("./connect");
    const client = new ConnectClient({
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: { id: "self" } as never,
      tokens: {
        access_token: ["access", "token"].join("-"),
        refresh_token: ["refresh", "token"].join("-"),
        expires_in: 3_600,
        token_type: "Bearer",
      },
      expires_at: Date.now() + 3_600_000,
    });
    vi.spyOn(client as never, "proof").mockResolvedValue({
      proof: "p",
      timestamp: "0",
      nonce: "n",
    } as never);
    setConnectClient(client);
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    return client;
  }

  function revoked401(): Response {
    return new Response(JSON.stringify({ code: "device_revoked", message: "device was revoked" }), {
      status: 401,
    });
  }

  it("stays signed out when only a swallowed request noticed the revocation", async () => {
    await signedInClient();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.endsWith("/v1/auth/logout")) return new Response(null, { status: 204 });
        if (url.endsWith("/v1/me")) {
          return new Response(
            JSON.stringify({ user: { id: "user-1" }, devices: [{ id: "self" }] }),
            { status: 200 },
          );
        }
        if (url.endsWith("/v1/machines")) return new Response("[]", { status: 200 });
        // Presence and pairings fail softly inside refresh(); the revocation
        // they report must still end the session.
        return revoked401();
      }),
    );

    expect(await refresh()).toBe(false);
    await vi.waitFor(() => expect(getRemoteState().error).toEqual({ kind: "deviceRemoved" }));

    expect(getRemoteState().phase).toBe("signed_out");
    expect(keys.rotations).toHaveLength(1);
  });

  it("shows the localized message, not the relay's text, when the account load fails", async () => {
    await signedInClient();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) =>
        String(input).endsWith("/v1/auth/logout")
          ? new Response(null, { status: 204 })
          : revoked401(),
      ),
    );

    expect(await refresh()).toBe(false);
    await vi.waitFor(() => expect(getRemoteState().error).toEqual({ kind: "deviceRemoved" }));

    expect(getRemoteState().phase).toBe("signed_out");
    expect(keys.rotations).toHaveLength(1);
  });

  it("maps connect's device_revoked code wherever it is described", () => {
    expect(toRemoteError(revokedError())).toEqual({ kind: "deviceRemoved" });
  });

  it("keeps the relay's text for revoking a device that is already revoked", () => {
    // 409 is about the device being revoked, not this one.
    const conflict = Object.assign(new Error("device is already revoked"), {
      code: "device_revoked",
      hint: null,
      status: 409,
    });
    expect(toRemoteError(conflict)).toEqual({ kind: "sent", text: "device is already revoked" });
  });
});
