import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Connection = {
  status: string;
  error: { code: string; message: string } | null;
};

const fake = vi.hoisted(() => {
  const storeListeners = new Set<() => void>();
  const readyListeners = new Set<(key: string) => void>();
  const state = {
    connected: [] as string[],
    connections: {} as Record<string, Connection>,
  };
  const client = {
    request: vi.fn(async (_body: unknown) => ({ type: "direct_devices", devices: [] })),
    stop: vi.fn(),
    reconnectNow: vi.fn(),
  };
  return {
    state,
    client,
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
  clientFor: (key: string) => (fake.state.connected.includes(key) ? fake.client : null),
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

const keys = vi.hoisted(() => ({
  identities: new Map<string, string>(),
  pending: new Map<string, string>(),
  listed: [] as string[],
  made: 0,
}));

vi.mock("./sshComputers", () => ({
  forgetPendingPairing: (id: string) => keys.pending.delete(id),
  forgetSshIdentity: async (id: string) => {
    keys.identities.delete(id);
  },
  noteSshComputerAdded: (computer: { id: string }) => keys.listed.push(computer.id),
  noteSshComputerRemoved: (id: string) => {
    keys.listed = keys.listed.filter((listed) => listed !== id);
  },
  savePendingPairing: async (id: string, psk: string) => {
    keys.pending.set(id, psk);
  },
  sshIdentity: async (id: string) => {
    if (!keys.identities.has(id)) {
      keys.made += 1;
      keys.identities.set(id, `identity-${keys.made}`);
    }
    return keys.identities.get(id) as string;
  },
}));

vi.mock("./sshClient", () => ({ sshSessionKey: (id: string) => `session.${id}` }));
vi.mock("@/lib/client/secure", () => ({
  decodeDirectPairing: async () => ({ psk: "ps".repeat(32), daemonPublic: "da".repeat(32) }),
}));
vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  identity_public: (identity: string) =>
    JSON.stringify({ noisePublic: identity === "identity-1" ? "AQID" : "BAUG" }),
}));
vi.mock("@/features/remote/connect", () => ({
  base64UrlToHex: (value: string) => `hex(${value})`,
}));
vi.mock("@/lib/platform/secrets", () => ({ forgetSecret: () => undefined }));

import { type SshShell, setSshShellForTests } from "@/lib/platform/sshShell";
import { adoptAdded, pairAgain, removeSshComputer, waitForSshHello } from "./sshActions";

const ID = "0123456789abcdef";
const KEY = `ssh:${ID}`;

function shell(overrides: Partial<SshShell> = {}): SshShell {
  const value: SshShell = {
    check: vi.fn(),
    trustHostKey: vi.fn(),
    add: vi.fn(),
    pairAgain: vi.fn(async () => "rein://pair?again"),
    computers: vi.fn(async () => [
      { id: ID, target: "me@box", label: "box", daemon_key: "", port: 52011, forward: "up" },
    ]),
    reconnect: vi.fn(),
    remove: vi.fn(async () => undefined),
    onProgress: async () => () => undefined,
    onForward: async () => () => undefined,
    ...overrides,
  } as SshShell;
  setSshShellForTests(value);
  return value;
}

const added = {
  computer: { id: ID, target: "me@box", label: "box", daemon_key: "", port: 52011, forward: "up" },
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

const refused: Connection = {
  status: "offline",
  error: { code: "unauthorized", message: "device is not paired" },
};

beforeEach(() => {
  fake.state.connected = [];
  fake.state.connections = {};
  fake.client.request.mockClear();
  fake.client.stop.mockClear();
  fake.client.reconnectNow.mockClear();
  fake.forgotThreads.mockClear();
  keys.identities.clear();
  keys.pending.clear();
  keys.listed = [];
  keys.made = 0;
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

describe("adding and pairing again (ADR-142)", () => {
  it("reports an add as done only after the hello, and forgets a refused one whole", async () => {
    const desktop = shell();
    const adding = adoptAdded(added as never);
    await vi.waitFor(() => expect(keys.listed).toContain(ID));
    expect(keys.pending.get(ID)).toBe("ps".repeat(32));
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.setConnection(KEY, refused);
    await expect(adding).rejects.toMatchObject({ kind: "pair_failed" });
    // Nothing half-added stays: Try again starts clean.
    expect(desktop.remove).toHaveBeenCalledWith(ID);
    expect(keys.listed).not.toContain(ID);
    expect(keys.pending.has(ID)).toBe(false);
    expect(keys.identities.has(ID)).toBe(false);
  });

  it("pairs again with a fresh key and a fresh session", async () => {
    shell();
    keys.identities.set(ID, "identity-revoked");
    fake.state.connected = [KEY];
    fake.state.connections[KEY] = { status: "online", error: null };
    const pairing = pairAgain(ID);
    await vi.waitFor(() => expect(fake.client.reconnectNow).toHaveBeenCalled());
    expect(keys.identities.has(ID)).toBe(false);
    expect(fake.client.stop).toHaveBeenCalled();
    fake.setConnection(KEY, { status: "connecting", error: null });
    fake.ready(KEY);
    await expect(pairing).resolves.toBeUndefined();
  });
});

describe("removing an SSH computer (ADR-142)", () => {
  it("revokes only the key this computer knows, and forgets it with its saved threads", async () => {
    const desktop = shell();
    keys.identities.set(ID, "identity-1");
    keys.identities.set("fedcba9876543210", "identity-2");
    fake.state.connected = [KEY];
    fake.state.connections[KEY] = { status: "online", error: null };
    keys.listed = [ID];
    await expect(removeSshComputer(ID)).resolves.toEqual({ revoked: true });
    expect(fake.client.request).toHaveBeenCalledWith({
      type: "revoke_direct_device",
      key: "hex(AQID)",
    });
    expect(desktop.remove).toHaveBeenCalledWith(ID);
    expect(keys.identities.has(ID)).toBe(false);
    expect(keys.identities.get("fedcba9876543210")).toBe("identity-2");
    expect(fake.forgotThreads).toHaveBeenCalledWith(KEY);
    expect(keys.listed).not.toContain(ID);
  });

  it("keeps the computer listed when the shell could not forget it", async () => {
    shell({
      remove: vi.fn(async () => {
        throw { kind: "other", detail: "read-only file system" };
      }),
    });
    keys.listed = [ID];
    keys.identities.set(ID, "identity-1");
    await expect(removeSshComputer(ID)).rejects.toMatchObject({ kind: "other" });
    expect(keys.listed).toContain(ID);
    expect(keys.identities.get(ID)).toBe("identity-1");
  });
});
