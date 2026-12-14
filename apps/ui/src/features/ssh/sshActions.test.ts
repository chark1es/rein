import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Connection = {
  status: string;
  error: { code: string; message: string } | null;
};

/**
 * One computer reached through two aliases (`ID` and `OTHER`), with the
 * allowlist of device keys its daemon accepts. Each alias's client revokes
 * on it as the daemon does: a key it does not know is `not_found`.
 */
const fake = vi.hoisted(() => {
  const storeListeners = new Set<() => void>();
  const readyListeners = new Set<(key: string) => void>();
  const state = {
    connected: [] as string[],
    connections: {} as Record<string, Connection>,
  };
  const allowed = new Set<string>();
  /** Requests that fail as a dropped link would, before reaching the host. */
  const failNext = { count: 0 };
  const clients = new Map<
    string,
    {
      request: ReturnType<typeof vi.fn>;
      stop: ReturnType<typeof vi.fn>;
      reconnectNow: ReturnType<typeof vi.fn>;
    }
  >();
  const clientOf = (key: string) => {
    let client = clients.get(key);
    if (!client) {
      client = {
        request: vi.fn(async (body: { type: string; key?: string }) => {
          if (failNext.count > 0) {
            failNext.count -= 1;
            throw new Error("the link dropped");
          }
          if (body.type === "revoke_direct_device" && body.key !== undefined) {
            if (!allowed.delete(body.key)) {
              throw { proto: { code: "not_found", message: "no device paired directly" } };
            }
          }
          return { type: "direct_devices", devices: [] };
        }),
        stop: vi.fn(),
        reconnectNow: vi.fn(),
      };
      clients.set(key, client);
    }
    return client;
  };
  return {
    state,
    allowed,
    failNext,
    clients,
    clientOf,
    storeListeners,
    readyListeners,
    setConnection(key: string, connection: Connection) {
      if (!state.connected.includes(key)) state.connected.push(key);
      state.connections[key] = connection;
      for (const listener of [...storeListeners]) listener();
    },
    ready(key: string) {
      for (const listener of [...readyListeners]) listener(key);
    },
    forgotThreads: vi.fn(async (_key: string) => undefined),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (key: string) => (fake.state.connected.includes(key) ? fake.clientOf(key) : null),
  connectedMachines: () => fake.state.connected,
  focusMachine: () => true,
  forgetSavedThreadsOf: fake.forgotThreads,
  getState: () => ({}),
  onMachineReady: (listener: (key: string) => void) => {
    fake.readyListeners.add(listener);
    return () => fake.readyListeners.delete(listener);
  },
  sliceFor: (key: string) =>
    fake.state.connections[key] ? { connection: fake.state.connections[key] } : undefined,
  store: {
    subscribe: (listener: () => void) => {
      fake.storeListeners.add(listener);
      return () => fake.storeListeners.delete(listener);
    },
  },
}));

/** This device's keychain. */
const keychain = vi.hoisted(() => ({ values: new Map<string, string>(), made: 0 }));

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: async (key: string) => keychain.values.get(key) ?? null,
  setSecret: async (key: string, value: string) => {
    keychain.values.set(key, value);
  },
  deleteSecret: async (key: string) => {
    keychain.values.delete(key);
  },
  forgetSecret: () => undefined,
}));

vi.mock("@/lib/client/secure", () => ({
  decodeDirectPairing: async () => ({ psk: "ps".repeat(32), daemonPublic: "da".repeat(32) }),
  ensureNamedIdentity: async (key: string) => {
    if (!keychain.values.has(key)) {
      keychain.made += 1;
      keychain.values.set(key, `identity-${keychain.made}`);
    }
    return keychain.values.get(key) as string;
  },
  forgetNamedIdentity: async (key: string) => {
    keychain.values.delete(key);
  },
}));

vi.mock("./sshClient", () => ({ sshSessionKey: (id: string) => `session.${id}` }));
vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  identity_public: (identity: string) => JSON.stringify({ noisePublic: identity }),
}));
vi.mock("@/features/remote/connect", () => ({
  base64UrlToHex: (value: string) => `hex(${value})`,
}));

import { type SshShell, setSshShellForTests } from "@/lib/platform/sshShell";
import { adoptAdded, pairAgain, removeSshComputer, waitForSshHello } from "./sshActions";
import {
  noteSshComputerAdded,
  resetSshComputersForTests,
  sshComputers,
  sshIdentity,
  sshIdentityKey,
  sshKeyRecord,
} from "./sshComputers";

const ID = "0123456789abcdef";
const KEY = `ssh:${ID}`;
/** The same computer, added again under another alias. */
const OTHER = "fedcba9876543210";

const online: Connection = { status: "online", error: null };
const refused: Connection = {
  status: "offline",
  error: { code: "unauthorized", message: "device is not paired" },
};

function computer(id: string) {
  return {
    id,
    target: "me@box",
    label: "box",
    daemon_key: "",
    port: 52011,
    forward: "up" as const,
  };
}

function shell(overrides: Partial<SshShell> = {}): SshShell {
  const value: SshShell = {
    check: vi.fn(),
    trustHostKey: vi.fn(),
    add: vi.fn(),
    pairAgain: vi.fn(async () => "rein://pair?again"),
    computers: vi.fn(async () => [computer(ID), computer(OTHER)]),
    reconnect: vi.fn(),
    remove: vi.fn(async () => undefined),
    onProgress: async () => () => undefined,
    onForward: async () => () => undefined,
    ...overrides,
  } as SshShell;
  setSshShellForTests(value);
  return value;
}

/** The public key the host knows an identity by. */
const publicOf = (identity: string) => `hex(${identity})`;

/**
 * `id`'s connection dials with the identity kept for it (made if there is
 * none, as the connection layer does), the host allowlists it, and its
 * hello arrives. Returns the key the host now accepts.
 */
async function handshake(id: string): Promise<string> {
  const key = publicOf(await sshIdentity(id));
  fake.allowed.add(key);
  fake.setConnection(`ssh:${id}`, { status: "connecting", error: null });
  fake.setConnection(`ssh:${id}`, online);
  fake.ready(`ssh:${id}`);
  return key;
}

const added = {
  computer: computer(ID),
  pairing: "rein://pair?x",
  report: {
    os: "Linux",
    arch: "x86_64",
    target: "x86_64-unknown-linux-musl",
    harnesses_found: [],
    harnesses_missing: [],
    reind: [],
  },
} as const;

/** Whether `promise` has settled once every queued step ran. */
async function settled(promise: Promise<unknown>): Promise<boolean> {
  let done = false;
  promise.then(
    () => {
      done = true;
    },
    () => {
      done = true;
    },
  );
  for (let index = 0; index < 50; index += 1) await Promise.resolve();
  return done;
}

beforeEach(() => {
  fake.state.connected = [];
  fake.state.connections = {};
  fake.allowed.clear();
  fake.failNext.count = 0;
  fake.clients.clear();
  fake.forgotThreads.mockClear();
  keychain.values.clear();
  keychain.made = 0;
  resetSshComputersForTests([computer(ID), computer(OTHER)]);
});

afterEach(() => {
  setSshShellForTests(null);
  vi.useRealTimers();
});

describe("waiting for an SSH computer's first hello (ADR-142)", () => {
  it("resolves on the authenticated hello", async () => {
    const hello = waitForSshHello(ID);
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.ready(KEY);
    await expect(hello).resolves.toBeUndefined();
  });

  it("fails when the computer refuses the pairing over a healthy tunnel", async () => {
    const hello = waitForSshHello(ID);
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.setConnection(KEY, refused);
    await expect(hello).rejects.toEqual({ kind: "pair_failed", detail: "device is not paired" });
  });

  it("does not take a refusal left from an earlier attempt for this one's answer", async () => {
    fake.setConnection(KEY, refused);
    const hello = waitForSshHello(ID);
    fake.setConnection(KEY, refused);
    // The redial starts, then its hello arrives.
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.ready(KEY);
    await expect(hello).resolves.toBeUndefined();
  });

  it("fails when nothing answers in time", async () => {
    vi.useFakeTimers();
    const hello = waitForSshHello(ID, { timeoutMs: 1_000 });
    const outcome = expect(hello).rejects.toMatchObject({ kind: "pair_failed" });
    await vi.advanceTimersByTimeAsync(1_001);
    await outcome;
  });
});

describe("adding (ADR-142)", () => {
  it("reports an add as done only after the hello, and forgets a refused one whole", async () => {
    resetSshComputersForTests([]);
    const desktop = shell();
    const adding = adoptAdded(added as never);
    await vi.waitFor(() => expect(sshComputers().map((known) => known.id)).toContain(ID));
    expect(keychain.values.get(`rein.ssh.pending.${ID}`)).toBe("ps".repeat(32));
    expect(await settled(adding)).toBe(false);
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.setConnection(KEY, refused);
    await expect(adding).rejects.toMatchObject({ kind: "pair_failed" });
    // Nothing half-added stays: Try again starts clean.
    expect(desktop.remove).toHaveBeenCalledWith(ID);
    expect(sshComputers().map((known) => known.id)).not.toContain(ID);
    expect(keychain.values.has(`rein.ssh.pending.${ID}`)).toBe(false);
    expect(keychain.values.has(sshIdentityKey(ID))).toBe(false);
  });
});

describe("pairing again (ADR-142)", () => {
  it("revokes the key it replaced once the new one said hello, over the new session", async () => {
    shell();
    const first = await handshake(ID);
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.clientOf(KEY).reconnectNow).toHaveBeenCalled());
    expect(fake.clientOf(KEY).stop).toHaveBeenCalled();
    // The old key is on record before it is dropped, and still allowed.
    expect((await sshKeyRecord(ID)).retired).toEqual([first]);
    expect(keychain.values.has(sshIdentityKey(ID))).toBe(false);
    expect(fake.allowed.has(first)).toBe(true);
    // Nothing is reported before the new key's hello.
    expect(await settled(pairing)).toBe(false);

    const second = await handshake(ID);
    await expect(pairing).resolves.toBeUndefined();
    expect(second).not.toBe(first);
    expect(fake.allowed.has(first)).toBe(false);
    expect(fake.allowed.has(second)).toBe(true);
    expect(await sshKeyRecord(ID)).toEqual({ retired: [], revoked: [first] });
  });

  it("fails on a refusal and puts the old key back", async () => {
    shell();
    const first = await handshake(ID);
    const before = keychain.values.get(sshIdentityKey(ID));
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.clientOf(KEY).reconnectNow).toHaveBeenCalled());
    expect(await settled(pairing)).toBe(false);
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.setConnection(KEY, refused);
    await expect(pairing).rejects.toMatchObject({ kind: "pair_failed" });
    // The connection that worked keeps its key; it is no longer retired.
    expect(keychain.values.get(sshIdentityKey(ID))).toBe(before);
    expect((await sshKeyRecord(ID)).retired).not.toContain(first);
    expect(fake.allowed.has(first)).toBe(true);
  });

  it("keeps a replaced key it could not revoke for the next connect and for Remove", async () => {
    shell();
    const first = await handshake(ID);
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.clientOf(KEY).reconnectNow).toHaveBeenCalled());
    // The revoke of the old key never reaches the computer.
    fake.failNext.count = 1;
    await handshake(ID);
    await expect(pairing).resolves.toBeUndefined();
    expect(fake.allowed.has(first)).toBe(true);
    expect((await sshKeyRecord(ID)).retired).toEqual([first]);
  });
});

describe("removing an SSH computer (ADR-142)", () => {
  it("revokes every key this desktop paired with it, and leaves another alias's alone", async () => {
    const desktop = shell();
    const first = await handshake(ID);
    const alias = await handshake(OTHER);
    // Pair again, and its revoke of the old key is lost on the way.
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.clientOf(KEY).reconnectNow).toHaveBeenCalled());
    fake.failNext.count = 1;
    const second = await handshake(ID);
    await pairing;
    expect(fake.allowed.has(first)).toBe(true);

    await expect(removeSshComputer(ID)).resolves.toEqual({ revoked: true });
    // Both keys this desktop ever paired as `ID` are refused now.
    expect(fake.allowed.has(first)).toBe(false);
    expect(fake.allowed.has(second)).toBe(false);
    // The same computer's other alias still works.
    expect(fake.allowed.has(alias)).toBe(true);
    expect(keychain.values.get(sshIdentityKey(OTHER))).toBeDefined();
    expect(desktop.remove).toHaveBeenCalledWith(ID);
    expect(keychain.values.has(sshIdentityKey(ID))).toBe(false);
    expect(await sshKeyRecord(ID)).toEqual({ retired: [], revoked: [] });
    expect(fake.forgotThreads).toHaveBeenCalledWith(KEY);
    expect(sshComputers().map((known) => known.id)).toEqual([OTHER]);
  });

  it("revokes this device's own key last, after the replaced ones", async () => {
    shell();
    const first = await handshake(ID);
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.clientOf(KEY).reconnectNow).toHaveBeenCalled());
    fake.failNext.count = 1;
    const second = await handshake(ID);
    await pairing;
    fake.clientOf(KEY).request.mockClear();
    await removeSshComputer(ID);
    expect(fake.clientOf(KEY).request.mock.calls.map(([body]) => body)).toEqual([
      { type: "revoke_direct_device", key: first },
      { type: "revoke_direct_device", key: second },
    ]);
  });

  it("says the revoke could not be confirmed when the computer is not connected", async () => {
    shell();
    const first = await handshake(ID);
    fake.setConnection(KEY, refused);
    await expect(removeSshComputer(ID)).resolves.toEqual({ revoked: false });
    expect(fake.allowed.has(first)).toBe(true);
  });

  it("keeps the computer listed when the shell could not forget it, and a retry knows the revoke worked", async () => {
    const remove = vi
      .fn<SshShell["remove"]>()
      .mockRejectedValueOnce({ kind: "other", detail: "read-only file system" })
      .mockResolvedValue(undefined);
    shell({ remove });
    const first = await handshake(ID);
    const identity = keychain.values.get(sshIdentityKey(ID));
    await expect(removeSshComputer(ID)).rejects.toMatchObject({ kind: "other" });
    expect(fake.allowed.has(first)).toBe(false);
    expect(sshComputers().map((known) => known.id)).toContain(ID);
    expect(keychain.values.get(sshIdentityKey(ID))).toBe(identity);

    // The computer refuses the revoked key now, so the retry cannot reach
    // it; the first attempt's revoke still counts.
    fake.setConnection(KEY, refused);
    await expect(removeSshComputer(ID)).resolves.toEqual({ revoked: true });
    expect(sshComputers().map((known) => known.id)).not.toContain(ID);
  });

  it("has nothing to revoke for a computer that never paired", async () => {
    shell();
    noteSshComputerAdded(computer(ID));
    await expect(removeSshComputer(ID)).resolves.toEqual({ revoked: true });
  });
});
