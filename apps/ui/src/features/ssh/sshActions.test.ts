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

/** This device's keychain; `locked` makes every strict read fail. */
const keychain = vi.hoisted(() => ({
  values: new Map<string, string>(),
  made: 0,
  locked: false,
}));

/**
 * The shell's key ledger, keyed as the real one is: by the computer's
 * destination (each test computer has its own daemon key), never by the id
 * of one attempt at adding it. Survives the shell forgetting an id.
 */
const ledger = vi.hoisted(() => ({
  entries: [] as { target: string; key: string }[],
  unreadable: false,
  targets: new Map<string, string>(),
}));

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

vi.mock("@/lib/client/secure", () => {
  const strict = (key: string) => {
    if (keychain.locked) throw new Error("the keychain is locked");
    return keychain.values.get(key) ?? null;
  };
  return {
    decodeDirectPairing: async () => ({ psk: "ps".repeat(32), daemonPublic: "da".repeat(32) }),
    // As `secure.ts` does: a new identity goes to `beforeFirstUse` first,
    // and is kept only once that returned.
    ensureNamedIdentity: async (
      key: string,
      beforeFirstUse?: (identity: string) => Promise<void>,
    ) => {
      const existing = strict(key);
      if (existing) return existing;
      keychain.made += 1;
      const identity = `identity-${keychain.made}`;
      await beforeFirstUse?.(identity);
      keychain.values.set(key, identity);
      return identity;
    },
    keptNamedIdentity: async (key: string) => strict(key),
    forgetNamedIdentity: async (key: string) => {
      keychain.values.delete(key);
    },
  };
});

vi.mock("./sshClient", () => ({ sshSessionKey: (id: string) => `session.${id}` }));
vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  identity_public: (identity: string) => JSON.stringify({ noisePublic: identity }),
}));
vi.mock("@/features/remote/connect", () => ({
  base64UrlToHex: (value: string) => `hex(${value})`,
}));

import { recordEdit, stepEdit } from "@/features/composer/draftUndo";
import { type SshShell, setSshShellForTests } from "@/lib/platform/sshShell";
import { adoptAdded, pairAgain, removeSshComputer, waitForSshHello } from "./sshActions";
import {
  noteSshComputerAdded,
  resetSshComputersForTests,
  sshComputers,
  sshIdentity,
  sshIdentityKey,
} from "./sshComputers";

const ID = "0123456789abcdef";
const KEY = `ssh:${ID}`;
/** The same computer, added again under another alias. */
const OTHER = "fedcba9876543210";
/** The id a second attempt at adding `ID`'s computer gets. */
const RETRY = "00112233445566ff";

const online: Connection = { status: "online", error: null };
const refused: Connection = {
  status: "offline",
  error: { code: "unauthorized", message: "device is not paired" },
};

function computer(id: string) {
  return {
    id,
    target: ledger.targets.get(id) ?? "me@box",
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
    suggestions: vi.fn(async () => []),
    reconnect: vi.fn(),
    remove: vi.fn(async () => undefined),
    keys: vi.fn(async (id: string) => {
      if (ledger.unreadable) throw { kind: "keys_unreadable", detail: "the ledger is corrupt" };
      const target = ledger.targets.get(id);
      return ledger.entries.filter((entry) => entry.target === target).map((entry) => entry.key);
    }),
    recordKey: vi.fn(async (id: string, key: string) => {
      const target = ledger.targets.get(id) as string;
      if (!ledger.entries.some((entry) => entry.target === target && entry.key === key)) {
        ledger.entries.push({ target, key });
      }
    }),
    keyRevoked: vi.fn(async (id: string, key: string) => {
      const target = ledger.targets.get(id);
      ledger.entries = ledger.entries.filter(
        (entry) => !(entry.target === target && entry.key === key),
      );
    }),
    onProgress: async () => () => undefined,
    onForward: async () => () => undefined,
    ...overrides,
  } as SshShell;
  setSshShellForTests(value);
  return value;
}

/** The public key the host knows an identity by. */
const publicOf = (identity: string) => `hex(${identity})`;

/** The keys on the ledger for `id`'s computer. */
const ledgerKeys = (id: string) =>
  ledger.entries
    .filter((entry) => entry.target === ledger.targets.get(id))
    .map((entry) => entry.key);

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
  keychain.locked = false;
  ledger.entries = [];
  ledger.unreadable = false;
  ledger.targets = new Map([
    [ID, "me@box"],
    [OTHER, "box-alias"],
    [RETRY, "me@box"],
  ]);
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

  it("writes a new key to the ledger before its first use, and uses none it could not write", async () => {
    const desktop = shell();
    const key = publicOf(await sshIdentity(ID));
    expect(ledgerKeys(ID)).toEqual([key]);
    expect(desktop.recordKey).toHaveBeenCalledWith(ID, key);

    shell({
      recordKey: vi.fn(async () => {
        throw { kind: "keys_unreadable", detail: "read-only file system" };
      }),
    });
    await expect(sshIdentity(OTHER)).rejects.toMatchObject({ kind: "keys_unreadable" });
    // No key the ledger does not know is ever kept, so none is ever sent.
    expect(keychain.values.has(sshIdentityKey(OTHER))).toBe(false);
  });

  it("revokes the key of a first hello that timed out after the host accepted it, then the next one on Remove", async () => {
    vi.useFakeTimers();
    resetSshComputersForTests([]);
    const desktop = shell();
    // The first attempt: the transport dials with a fresh key, the host
    // allowlists it, then the tunnel drops before the hello comes back.
    const adding = adoptAdded(added as never);
    const failed = expect(adding).rejects.toMatchObject({ kind: "pair_failed" });
    await vi.waitFor(() => expect(sshComputers().map((known) => known.id)).toContain(ID));
    const first = publicOf(await sshIdentity(ID));
    fake.allowed.add(first);
    await vi.advanceTimersByTimeAsync(45_001);
    await failed;
    expect(desktop.remove).toHaveBeenCalledWith(ID);
    expect(keychain.values.has(sshIdentityKey(ID))).toBe(false);
    // Forgotten here, but not on the ledger: the host may trust it.
    expect(ledgerKeys(ID)).toEqual([first]);
    vi.useRealTimers();

    // Add again: a new id for the same computer, and a new key.
    const retried = adoptAdded({ ...added, computer: computer(RETRY) } as never);
    await vi.waitFor(() => expect(sshComputers().map((known) => known.id)).toContain(RETRY));
    const second = await handshake(RETRY);
    await retried;
    // The earlier attempt's key is revoked over the new session.
    await vi.waitFor(() => expect(fake.allowed.has(first)).toBe(false));
    expect(fake.allowed.has(second)).toBe(true);

    await expect(removeSshComputer(RETRY)).resolves.toEqual({ revoked: true });
    expect(fake.allowed.has(first)).toBe(false);
    expect(fake.allowed.has(second)).toBe(false);
    expect(ledgerKeys(RETRY)).toEqual([]);
  });
});

describe("pairing again (ADR-142)", () => {
  it("revokes the key it replaced once the new one said hello, over the new session", async () => {
    shell();
    const first = await handshake(ID);
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.clientOf(KEY).reconnectNow).toHaveBeenCalled());
    expect(fake.clientOf(KEY).stop).toHaveBeenCalled();
    // The old key is on the ledger before it is dropped, and still allowed.
    expect(ledgerKeys(ID)).toEqual([first]);
    expect(keychain.values.has(sshIdentityKey(ID))).toBe(false);
    expect(fake.allowed.has(first)).toBe(true);
    // Nothing is reported before the new key's hello.
    expect(await settled(pairing)).toBe(false);

    const second = await handshake(ID);
    await expect(pairing).resolves.toBeUndefined();
    expect(second).not.toBe(first);
    expect(fake.allowed.has(first)).toBe(false);
    expect(fake.allowed.has(second)).toBe(true);
    expect(ledgerKeys(ID)).toEqual([second]);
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
    // The connection that worked keeps its key, and it is never revoked.
    expect(keychain.values.get(sshIdentityKey(ID))).toBe(before);
    expect(fake.allowed.has(first)).toBe(true);
    fake.ready(KEY);
    await Promise.resolve();
    expect(fake.allowed.has(first)).toBe(true);
    expect(ledgerKeys(ID)).toContain(first);
  });

  it("stops before changing anything when the kept key cannot be read", async () => {
    const desktop = shell();
    const first = await handshake(ID);
    keychain.locked = true;
    await expect(pairAgain(ID)).rejects.toMatchObject({ kind: "keys_unreadable" });
    expect(desktop.pairAgain).not.toHaveBeenCalled();
    keychain.locked = false;
    expect(keychain.values.has(sshIdentityKey(ID))).toBe(true);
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
    expect(ledgerKeys(ID)).toContain(first);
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
    expect(ledgerKeys(ID)).toEqual([]);
    expect(ledgerKeys(OTHER)).toEqual([alias]);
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
    const draft = { key: "draft", host: "h", computer: KEY };
    recordEdit(draft, { text: "a secret", caret: 0 }, { text: "", caret: 0 });
    await removeSshComputer(ID);
    expect(stepEdit(draft, "", "undo")).toBeNull();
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
    // The row goes, but the ledger keeps the key for the next add.
    expect(ledgerKeys(ID)).toEqual([first]);
  });

  it("keeps the row and sends nothing when the keychain refuses to be read", async () => {
    const desktop = shell();
    const first = await handshake(ID);
    fake.clientOf(KEY).request.mockClear();
    // Locked or denied: not the same as never paired.
    keychain.locked = true;
    await expect(removeSshComputer(ID)).rejects.toMatchObject({ kind: "keys_unreadable" });
    expect(fake.clientOf(KEY).request).not.toHaveBeenCalled();
    expect(desktop.remove).not.toHaveBeenCalled();
    expect(sshComputers().map((known) => known.id)).toContain(ID);
    expect(fake.allowed.has(first)).toBe(true);
    expect(ledgerKeys(ID)).toEqual([first]);

    keychain.locked = false;
    await expect(removeSshComputer(ID)).resolves.toEqual({ revoked: true });
    expect(fake.allowed.has(first)).toBe(false);
  });

  it("keeps the row and sends nothing when the ledger cannot be read", async () => {
    const desktop = shell();
    const first = await handshake(ID);
    fake.clientOf(KEY).request.mockClear();
    ledger.unreadable = true;
    await expect(removeSshComputer(ID)).rejects.toMatchObject({ kind: "keys_unreadable" });
    expect(fake.clientOf(KEY).request).not.toHaveBeenCalled();
    expect(desktop.remove).not.toHaveBeenCalled();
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
