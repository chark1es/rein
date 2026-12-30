import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it, vi } from "vitest";
import { decodeBinaryRelayData, encodeBinaryRelayData } from "./relayFrames";
import { RelaySocketPool } from "./relaySockets";
import {
  ACTIVE_TICK_WINDOW_MS,
  createSecureTransportFactory,
  directEndpointUrl,
  ensureDeviceIdentity,
  ensureNamedIdentity,
  forgetNamedIdentity,
  HIDDEN_TICK_MS,
  IDLE_TICK_MS,
  keptNamedIdentity,
  kindForEndpoint,
  normalizeSecureUrl,
  noSecurePathClose,
  RelayMintError,
  remoteSessionKey,
  rotateDeviceIdentity,
  type SecureTransport,
} from "./secure";

const secrets = vi.hoisted(() => {
  const store = new Map<string, string>();
  return {
    store,
    getSecret: async (key: string) => store.get(key) ?? null,
    peekSecret: (key: string) => store.get(key) ?? null,
    setSecret: async (key: string, value: string) => {
      store.set(key, value);
    },
    forgetSecret: (key: string) => {
      store.delete(key);
    },
    deleteSecret: async (key: string) => {
      store.delete(key);
    },
  };
});

const identities = vi.hoisted(() => ({ count: 0 }));

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: secrets.getSecret,
  getSecretStrict: secrets.getSecret,
  peekSecret: secrets.peekSecret,
  setSecret: secrets.setSecret,
  forgetSecret: secrets.forgetSecret,
  deleteSecret: secrets.deleteSecret,
  onSecretNotSaved: () => () => undefined,
  onSecretSaved: () => () => undefined,
}));

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));

/**
 * A stand-in for the wasm core: it records what the adapter told it and lets
 * a test fire the core's callbacks (status, ticket, re-dial, close).
 */
type FakeCore = {
  config: { sessionId?: string; resumeToken?: string; paths?: Array<{ endpoint: string }> };
  callbacks: Record<string, (...args: never[]) => void>;
  calls: Array<[string, ...unknown[]]>;
  /** Runs inside `path_closed`, like the engine ending the session there. */
  onPathClosed?: () => void;
  /** Runs inside `receive`, e.g. to throw like a packet the engine refuses. */
  onReceive?: () => void;
  /** How many times the adapter ticked the core. */
  ticks: number;
};

const cores = vi.hoisted(() => [] as FakeCore[]);
const upgradeMode = vi.hoisted(() => ({ enabled: false }));
const deadlineMode = vi.hoisted(() => ({
  fn: null as ((nowMs: number) => number | undefined) | null,
}));

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect: (json: string) => {
    const core: FakeCore = { config: JSON.parse(json), callbacks: {}, calls: [], ticks: 0 };
    cores.push(core);
    const record =
      (name: string) =>
      (...args: unknown[]) => {
        core.calls.push([name, ...args]);
      };
    const on = (name: string) => (callback: (...args: never[]) => void) => {
      core.callbacks[name] = callback;
    };
    let pathCount = core.config.paths?.length ?? 0;
    const base = {
      status_json: () => "{}",
      send: record("send"),
      tick: () => {
        core.ticks += 1;
      },
      path_open: record("path_open"),
      ...(upgradeMode.enabled
        ? {
            prepare_upgrade_handshake: () => Uint8Array.of(1, 2),
            seed_path_rtt: record("seed_path_rtt"),
          }
        : {}),
      path_closed: (...args: unknown[]) => {
        core.calls.push(["path_closed", ...args]);
        core.onPathClosed?.();
      },
      receive: (...args: unknown[]) => {
        core.calls.push(["receive", ...args]);
        core.onReceive?.();
      },
      redial_now: record("redial_now"),
      remove_path: record("remove_path"),
      path_restarting: record("path_restarting"),
      add_path: (kind: string, endpoint: string) => {
        core.calls.push(["add_path", kind, endpoint]);
        pathCount += 1;
        return pathCount - 1;
      },
      on_packet: on("packet"),
      on_frame: on("frame"),
      on_status: on("status"),
      on_ticket: on("ticket"),
      on_redial: on("redial"),
      on_closed: on("closed"),
      close: record("close"),
      free: () => undefined,
    };
    if (deadlineMode.fn) {
      return {
        ...base,
        next_deadline: (now: number) => deadlineMode.fn?.(now),
      };
    }
    return base;
  },
  generate_identity: () => {
    identities.count += 1;
    return `identity-${identities.count}`;
  },
  parse_pairing: () => "{}",
}));

const here = dirname(fileURLToPath(import.meta.url));
/** apps/ui/src/lib/client -> repository root. */
const repo = resolve(here, "../../../../..");
const read = (relative: string): string => readFileSync(resolve(repo, relative), "utf8");

describe("a direct pairing's endpoint", () => {
  it("is the URL the transport dials, for every shape `reind pair --direct` writes", () => {
    expect(directEndpointUrl("192.168.1.20:47800")).toBe("ws://192.168.1.20:47800/secure");
    expect(directEndpointUrl(" ws://192.168.1.20:47800 ")).toBe("ws://192.168.1.20:47800/secure");
    expect(directEndpointUrl("https://atlas.tail1234.ts.net")).toBe(
      "wss://atlas.tail1234.ts.net/secure",
    );
    expect(directEndpointUrl("[fd00::1]:47800")).toBe("ws://[fd00::1]:47800/secure");
  });

  it("is refused when the transport could never dial it", () => {
    for (const endpoint of [
      "",
      "ftp://192.168.1.20:47800",
      "[::1",
      "ws://",
      "me:pw@host:1",
      // A WebSocket URL cannot carry a fragment, not even an empty one.
      "ws://192.168.1.20:47800/secure#notes",
      "192.168.1.20:47800#",
    ]) {
      expect(() => directEndpointUrl(endpoint), endpoint).toThrow();
    }
  });
});

describe("candidate URLs", () => {
  it("turns a bare LAN or mDNS host into a cleartext secure endpoint", () => {
    expect(normalizeSecureUrl("192.168.1.20:47800")).toBe("ws://192.168.1.20:47800/secure");
    expect(normalizeSecureUrl("daemon.local:47800")).toBe("ws://daemon.local:47800/secure");
    expect(normalizeSecureUrl("100.101.102.103:47800")).toBe("ws://100.101.102.103:47800/secure");
  });

  it("keeps an explicit ws(s) candidate and maps http(s) onto it", () => {
    expect(normalizeSecureUrl("ws://192.168.1.20:47800/secure")).toBe(
      "ws://192.168.1.20:47800/secure",
    );
    expect(normalizeSecureUrl("http://daemon.local:47800")).toBe("ws://daemon.local:47800/secure");
    expect(normalizeSecureUrl("https://relay.example.com/relay")).toBe(
      "wss://relay.example.com/relay",
    );
  });

  it("ranks CGNAT and MagicDNS candidates as tailscale", () => {
    expect(kindForEndpoint("ws://100.64.0.1:47800/secure")).toBe("tailscale");
    expect(kindForEndpoint("ws://100.127.255.254:47800/secure")).toBe("tailscale");
    expect(kindForEndpoint("wss://host.tail1234.ts.net/secure")).toBe("tailscale");
    expect(kindForEndpoint("ws://192.168.1.20:47800/secure")).toBe("direct");
    expect(kindForEndpoint("ws://daemon.local:47800/secure")).toBe("direct");
  });
});

describe("mobile cleartext policy", () => {
  it("lets a release Android build reach private, CGNAT and mDNS candidates", () => {
    const xml = read("apps/mobile/native/android/app/src/main/res/xml/network_security_config.xml");
    expect(xml).toMatch(/<base-config cleartextTrafficPermitted="true"/);

    const gradle = read("apps/mobile/native/android/app/build.gradle.kts");
    expect(gradle).toMatch(/manifestPlaceholders\["usesCleartextTraffic"\] = "true"/);
  });

  it("trusts a certificate authority the person installed, for a self-hosted relay", () => {
    // ADR-270: also what makes Android skip certificate transparency there.
    const xml = read("apps/mobile/native/android/app/src/main/res/xml/network_security_config.xml");
    const anchors = [...xml.matchAll(/<certificates src="([^"]+)"/g)].map((match) => match[1]);
    expect(anchors).toEqual(["system", "user"]);
  });

  it("keeps iOS ATS to DNS-name exceptions instead of inert CIDR keys", () => {
    const plist = read("apps/mobile/src-tauri/Info.plist");
    expect(plist).toContain("<key>NSAllowsLocalNetworking</key>");
    for (const host of ["local", "ts.net"]) {
      expect(plist).toContain(`<key>${host}</key>`);
    }
    // ATS matches DNS names, not address ranges, so a CIDR key is inert and
    // must not creep back in as if it excepted private/CGNAT IP literals.
    for (const cidr of ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10"]) {
      expect(plist).not.toContain(`<key>${cidr}</key>`);
    }

    const tauri = JSON.parse(read("apps/mobile/src-tauri/tauri.conf.json")) as {
      bundle: { iOS: { infoPlist?: string } };
    };
    expect(tauri.bundle.iOS.infoPlist).toBe("Info.plist");
  });
});

/** A socket that records the endpoint without ever opening. */
class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static readonly opened: string[] = [];
  static readonly instances: FakeSocket[] = [];

  readyState = FakeSocket.CONNECTING;
  binaryType = "blob";
  onopen: (() => void) | null = null;
  onmessage: ((message: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: ((event: { reason: string }) => void) | null = null;

  constructor(readonly url: string) {
    FakeSocket.opened.push(url);
    FakeSocket.instances.push(this);
  }

  readonly sent: unknown[] = [];
  send(data: unknown): void {
    this.sent.push(data);
  }
  close(): void {
    this.readyState = FakeSocket.CLOSED;
  }
  /** The network accepted the socket. */
  accept(): void {
    this.readyState = FakeSocket.OPEN;
    this.onopen?.();
  }
}

async function flush(): Promise<void> {
  for (let index = 0; index < 50; index += 1) await Promise.resolve();
}

async function waitFor(condition: () => boolean): Promise<void> {
  for (let index = 0; index < 200; index += 1) {
    if (condition()) return;
    await flush();
  }
  throw new Error("condition was never met");
}

describe("secure transport cancellation", () => {
  it("does not open a socket from a config attempt a wake abandoned", async () => {
    FakeSocket.opened.length = 0;
    const previous = globalThis.WebSocket;
    Object.defineProperty(globalThis, "WebSocket", {
      value: FakeSocket,
      configurable: true,
      writable: true,
    });
    try {
      const mints: Array<(url: string | null) => void> = [];
      const factory = createSecureTransportFactory({
        remote: {
          daemonPublic: "aa".repeat(32),
          paths: [{ kind: "relay", endpoint: "wss://relay.invalid/relay" }],
          machineId: "machine",
          sessionKey: "test.session",
        },
        mintRelayUrl: () =>
          new Promise<string | null>((resolve) => {
            mints.push(resolve);
          }),
      });
      const context = { url: "ws://daemon.test:47800/secure", token: null, attempt: 0 };
      const handlers = {
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: () => undefined,
        onError: () => undefined,
      };

      const abandoned = factory(context);
      abandoned.connect(handlers);
      await waitFor(() => mints.length === 1);

      // A browser wake replaces the transport while its config is still
      // being resolved.
      abandoned.close();
      const replacement = factory(context);
      replacement.connect(handlers);
      await waitFor(() => mints.length === 2);

      mints[0]?.("wss://relay.invalid/first");
      mints[1]?.("wss://relay.invalid/second");
      await flush();

      expect(FakeSocket.opened).toEqual(["wss://relay.invalid/second?binary=1"]);
      replacement.close();
    } finally {
      Object.defineProperty(globalThis, "WebSocket", {
        value: previous,
        configurable: true,
        writable: true,
      });
    }
  });
});

describe("a computer added over SSH (ADR-142)", () => {
  it("keeps a key of its own per computer, apart from the device's, and renews it once forgotten", async () => {
    const own = await ensureDeviceIdentity();
    const box = await ensureNamedIdentity("rein.ssh.identity.box");
    const alias = await ensureNamedIdentity("rein.ssh.identity.alias");
    expect(new Set([own, box, alias]).size).toBe(3);
    // Kept: the same computer gets the same key again.
    expect(await ensureNamedIdentity("rein.ssh.identity.box")).toBe(box);
    // Removing one forgets only its key; the device's and the other stay.
    await forgetNamedIdentity("rein.ssh.identity.box");
    const renewed = await ensureNamedIdentity("rein.ssh.identity.box");
    expect(renewed).not.toBe(box);
    expect(await ensureNamedIdentity("rein.ssh.identity.alias")).toBe(alias);
    expect(await ensureDeviceIdentity()).toBe(own);
  });

  it("hands a new key to its ledger before keeping it, and keeps none the ledger refused", async () => {
    const seen: { identity: string; kept: string | null }[] = [];
    const made = await ensureNamedIdentity("rein.ssh.identity.ledgered", async (identity) => {
      seen.push({ identity, kept: await secrets.getSecret("rein.ssh.identity.ledgered") });
    });
    // Written down first: nothing was kept, so nothing could be used, yet.
    expect(seen).toEqual([{ identity: made, kept: null }]);
    // A kept key is not new: the ledger is not asked again.
    await ensureNamedIdentity("rein.ssh.identity.ledgered", async () => {
      throw new Error("not asked");
    });

    await expect(
      ensureNamedIdentity("rein.ssh.identity.refused", async () => {
        throw new Error("the ledger could not be written");
      }),
    ).rejects.toThrow("the ledger could not be written");
    expect(await keptNamedIdentity("rein.ssh.identity.refused")).toBeNull();
  });

  it("dials with the computer's own key, read on every attempt", async () => {
    const previous = globalThis.WebSocket;
    Object.defineProperty(globalThis, "WebSocket", {
      value: FakeSocket,
      configurable: true,
      writable: true,
    });
    try {
      let key = "identity-for-box";
      const factory = createSecureTransportFactory({
        remote: {
          daemonPublic: "aa".repeat(32),
          paths: [{ kind: "direct", endpoint: "ws://127.0.0.1:52012/secure" }],
          machineId: "ssh:fedcba9876543210",
          sessionKey: "test.ssh.session.identity",
          identity: async () => key,
        },
      });
      const context = { url: "ws://127.0.0.1:52012/secure", token: null, attempt: 0 };
      const handlers = {
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: () => undefined,
        onError: () => undefined,
      };
      const before = cores.length;
      const first = factory(context);
      first.connect(handlers);
      await waitFor(() => cores.length === before + 1);
      expect((cores[before] as FakeCore & { config: { identity?: string } }).config.identity).toBe(
        "identity-for-box",
      );
      first.close();
      key = "renewed-identity";
      const second = factory({ ...context, attempt: 1 });
      second.connect(handlers);
      await waitFor(() => cores.length === before + 2);
      expect(
        (cores[before + 1] as FakeCore & { config: { identity?: string } }).config.identity,
      ).toBe("renewed-identity");
      second.close();
    } finally {
      Object.defineProperty(globalThis, "WebSocket", {
        value: previous,
        configurable: true,
        writable: true,
      });
    }
  });

  it("presents its one-time secret until a handshake succeeds, then never again", async () => {
    const previous = globalThis.WebSocket;
    Object.defineProperty(globalThis, "WebSocket", {
      value: FakeSocket,
      configurable: true,
      writable: true,
    });
    try {
      let pending: string | null = "bb".repeat(32);
      const paired = vi.fn(() => {
        pending = null;
      });
      const factory = createSecureTransportFactory({
        remote: {
          daemonPublic: "aa".repeat(32),
          paths: [{ kind: "direct", endpoint: "ws://127.0.0.1:52011/secure" }],
          machineId: "ssh:0123456789abcdef",
          sessionKey: "test.ssh.session",
          pendingPsk: async () => pending,
          onPaired: paired,
        },
      });
      const context = { url: "ws://127.0.0.1:52011/secure", token: null, attempt: 0 };
      const handlers = {
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: () => undefined,
        onError: () => undefined,
      };
      const before = cores.length;
      const first = factory(context);
      first.connect(handlers);
      await waitFor(() => cores.length === before + 1);
      const core = cores[before] as FakeCore & { config: { psk?: string } };
      expect(core.config.psk).toBe("bb".repeat(32));
      expect(paired).not.toHaveBeenCalled();
      (core.callbacks.ticket as (token: string) => void)("ticket-1");
      expect(paired).toHaveBeenCalledTimes(1);
      // A later ticket on the same session is not a second pairing.
      (core.callbacks.ticket as (token: string) => void)("ticket-2");
      expect(paired).toHaveBeenCalledTimes(1);
      first.close();

      const second = factory({ ...context, attempt: 1 });
      second.connect(handlers);
      await waitFor(() => cores.length === before + 2);
      const next = cores[before + 1] as FakeCore & { config: { psk?: string } };
      expect(next.config.psk).toBeUndefined();
      second.close();
    } finally {
      Object.defineProperty(globalThis, "WebSocket", {
        value: previous,
        configurable: true,
        writable: true,
      });
    }
  });
});

describe("secure transport close", () => {
  it("names the kind when every path closed, so a waiting request is worded by the client", async () => {
    FakeSocket.instances.length = 0;
    const previous = globalThis.WebSocket;
    Object.defineProperty(globalThis, "WebSocket", {
      value: FakeSocket,
      configurable: true,
      writable: true,
    });
    try {
      const factory = createSecureTransportFactory({
        remote: {
          daemonPublic: "aa".repeat(32),
          paths: [{ kind: "relay", endpoint: "wss://relay.invalid/relay" }],
          machineId: "machine",
          sessionKey: "test.session.close",
        },
        mintRelayUrl: async () => "wss://relay.invalid/minted",
      });
      const frames: Array<{ code: number; reason: string; error?: { kind: string } }> = [];
      const transport = factory({ url: "ws://daemon.test:47800/secure", token: null, attempt: 0 });
      transport.connect({
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: (frame) => frames.push(frame),
        onError: () => undefined,
      });
      await waitFor(() => FakeSocket.instances.length === 1);

      FakeSocket.instances[0]?.onclose?.({ reason: "" });

      expect(frames).toHaveLength(1);
      expect(frames[0]?.code).toBe(1011);
      expect(frames[0]?.error).toEqual({ kind: "allPathsClosed" });
    } finally {
      Object.defineProperty(globalThis, "WebSocket", {
        value: previous,
        configurable: true,
        writable: true,
      });
    }
  });

  it("names the kind when no secure path is left, and keeps the engine's own detail as sent", () => {
    expect(noSecurePathClose(undefined).error).toEqual({
      kind: "noSecurePath",
      message: undefined,
    });
    expect(noSecurePathClose("relay refused the ticket").error).toEqual({
      kind: "noSecurePath",
      message: "relay refused the ticket",
    });
  });
});

describe("device identity", () => {
  it("replaces the identity and the resume tickets bound to it, and keeps the pairing", async () => {
    secrets.store.clear();
    const first = await ensureDeviceIdentity();
    expect(await ensureDeviceIdentity()).toBe(first);
    secrets.store.set("rein.secure.session", "{}");
    secrets.store.set(remoteSessionKey("mac_1"), "{}");
    secrets.store.set("rein.secure.session.mac_1.probe", "{}");
    secrets.store.set("rein.secure.session.mac_1.update", "{}");
    secrets.store.set(remoteSessionKey("mac_2"), "{}");
    secrets.store.set("rein.secure.pin", "{}");
    secrets.store.set("rein.secure.pending", "{}");

    const rotated = await rotateDeviceIdentity(["mac_1"]);

    expect(rotated).not.toBe(first);
    expect(await ensureDeviceIdentity()).toBe(rotated);
    expect(secrets.store.has("rein.secure.session")).toBe(false);
    expect(secrets.store.has(remoteSessionKey("mac_1"))).toBe(false);
    // The side sessions' tickets (ADR-095) go with it.
    expect(secrets.store.has("rein.secure.session.mac_1.probe")).toBe(false);
    expect(secrets.store.has("rein.secure.session.mac_1.update")).toBe(false);
    // Not named, so it clears itself after one failed resume instead.
    expect(secrets.store.has(remoteSessionKey("mac_2"))).toBe(true);
    expect(secrets.store.has("rein.secure.pin")).toBe(true);
    expect(secrets.store.has("rein.secure.pending")).toBe(true);
  });

  it("never hands out the old identity once a rotation has started", async () => {
    secrets.store.clear();
    const old = await ensureDeviceIdentity();

    const rotation = rotateDeviceIdentity();
    const during = ensureDeviceIdentity();

    expect(await during).toBe(await rotation);
    expect(await during).not.toBe(old);
  });

  it("creates one identity for concurrent first callers", async () => {
    secrets.store.clear();
    const [a, b] = await Promise.all([ensureDeviceIdentity(), ensureDeviceIdentity()]);
    expect(a).toBe(b);
  });
});

describe("secure transport admission (ADR-057)", () => {
  async function withFakeSockets(run: () => Promise<void>): Promise<void> {
    FakeSocket.opened.length = 0;
    FakeSocket.instances.length = 0;
    const previous = globalThis.WebSocket;
    Object.defineProperty(globalThis, "WebSocket", {
      value: FakeSocket,
      configurable: true,
      writable: true,
    });
    try {
      await run();
    } finally {
      Object.defineProperty(globalThis, "WebSocket", {
        value: previous,
        configurable: true,
        writable: true,
      });
    }
  }

  const remote = {
    daemonPublic: "aa".repeat(32),
    paths: [{ kind: "direct" as const, endpoint: "ws://192.168.1.20:47800/secure" }],
    machineId: "machine",
    sessionKey: "test.session.admit",
  };
  const context = { url: "ws://daemon.test:47800/secure", token: null, attempt: 0 };

  it("never dials a machine that is switched off, not even on a direct path", async () => {
    await withFakeSockets(async () => {
      const frames: Array<{ code: number; error?: { kind: string } }> = [];
      const mint = vi.fn(async () => "wss://relay.invalid/minted");
      const transport = createSecureTransportFactory({
        remote,
        admit: async () => false,
        mintRelayUrl: mint,
      })(context);
      transport.connect({
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: (frame) => frames.push(frame),
        onError: () => undefined,
      });
      await waitFor(() => frames.length === 1);

      expect(frames[0]?.error).toEqual({ kind: "relayHostDisabled" });
      expect(FakeSocket.opened).toEqual([]);
      expect(mint).not.toHaveBeenCalled();
    });
  });

  it("waits for the answer before opening any path", async () => {
    await withFakeSockets(async () => {
      let admit: (ok: boolean) => void = () => undefined;
      const transport = createSecureTransportFactory({
        remote,
        admit: () =>
          new Promise<boolean>((resolve) => {
            admit = resolve;
          }),
        mintRelayUrl: async () => null,
      })(context);
      transport.connect({
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: () => undefined,
        onError: () => undefined,
      });
      await flush();
      expect(FakeSocket.opened).toEqual([]);

      admit(true);
      await waitFor(() => FakeSocket.opened.length === 1);
      expect(FakeSocket.opened).toEqual(["ws://192.168.1.20:47800/secure"]);
      transport.close();
    });
  });
});

type CloseFrame = { code: number; reason: string; error?: { kind: string } };

/** Runs `body` with `FakeSocket` installed as the global WebSocket. */
async function withSockets(body: () => Promise<void>): Promise<void> {
  FakeSocket.instances.length = 0;
  FakeSocket.opened.length = 0;
  cores.length = 0;
  const previous = globalThis.WebSocket;
  Object.defineProperty(globalThis, "WebSocket", {
    value: FakeSocket,
    configurable: true,
    writable: true,
  });
  try {
    await body();
  } finally {
    Object.defineProperty(globalThis, "WebSocket", {
      value: previous,
      configurable: true,
      writable: true,
    });
  }
}

function start(options: Parameters<typeof createSecureTransportFactory>[0]) {
  const frames: CloseFrame[] = [];
  const errors: Array<{ kind: string }> = [];
  let opened = 0;
  let slept = 0;
  const transport = createSecureTransportFactory(options)({
    url: "ws://daemon.test:47800/secure",
    token: null,
    attempt: 0,
  }) as SecureTransport;
  transport.connect({
    onOpen: () => {
      opened += 1;
    },
    onMessage: () => undefined,
    onClose: (frame) => frames.push(frame),
    onError: (error) => errors.push(error),
    onSlept: () => {
      slept += 1;
    },
  });
  return { transport, frames, errors, opened: () => opened, slept: () => slept };
}

function remote(
  paths: Array<{ kind: "direct" | "tailscale" | "relay"; endpoint: string }>,
  sessionKey: string,
  latestPaths?: () => Array<{ kind: "direct" | "tailscale" | "relay"; endpoint: string }> | null,
) {
  return {
    daemonPublic: "aa".repeat(32),
    paths,
    machineId: "machine",
    sessionKey,
    latestPaths: latestPaths ?? null,
  };
}

const status = (state: string, detail: string | null = null) =>
  JSON.stringify({ session_id: "11".repeat(16), state, active: null, candidates: [], detail });

describe("secure transport while every path is down", () => {
  it("stays open while degraded, so the client keeps its session, and closes only when offline", async () => {
    await withSockets(async () => {
      const { frames, opened } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.degraded",
        ),
      });
      await waitFor(() => cores.length === 1);
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      await flush();
      expect(opened()).toBe(1);

      (core.callbacks.status as (json: string) => void)(status("degraded", "all paths failed"));
      await flush();
      expect(frames).toEqual([]);

      (core.callbacks.status as (json: string) => void)(status("offline"));
      await flush();
      expect(frames).toHaveLength(1);
      expect(frames[0]?.code).toBe(1011);
    });
  });

  it.each([
    ["ws", 200],
    ["wss", 300],
  ] as const)("seeds %s upgrade RTT before the fallback frame", async (scheme, elapsed) => {
    await withSockets(async () => {
      upgradeMode.enabled = true;
      const clock = vi.spyOn(performance, "now").mockReturnValue(500);
      try {
        const endpoint = `${scheme}://daemon.test/secure`;
        const { transport } = start({
          remote: remote([{ kind: "direct", endpoint }], "test.upgrade"),
        });
        await waitFor(() => FakeSocket.instances.length === 1);
        const socket = FakeSocket.instances[0] as FakeSocket;
        expect(socket.url).toBe(`${endpoint}?hs=0102`);
        clock.mockReturnValue(500 + elapsed);
        socket.accept();
        expect(cores[0]?.calls).toContainEqual(["seed_path_rtt", 0, 100]);
        expect(socket.sent).toHaveLength(1);
        transport.close();
      } finally {
        upgradeMode.enabled = false;
        clock.mockRestore();
      }
    });
  });

  it("replaces a path's socket when the engine re-dials it, ignoring the old socket's late close", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.redial",
        ),
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const core = cores[0] as FakeCore;
      const first = FakeSocket.instances[0] as FakeSocket;
      first.accept();
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));

      (core.callbacks.redial as (index: number) => void)(0);
      await waitFor(() => FakeSocket.instances.length === 2);
      expect(first.readyState).toBe(FakeSocket.CLOSED);
      expect(FakeSocket.opened).toEqual([
        "ws://192.168.1.20:47810/secure",
        "ws://192.168.1.20:47810/secure",
      ]);

      // The retired socket's close arrives late: it must not fail the new one.
      core.calls.length = 0;
      first.onclose?.({ reason: "" });
      expect(core.calls.filter(([name]) => name === "path_closed")).toEqual([]);

      const second = FakeSocket.instances[1] as FakeSocket;
      second.accept();
      expect(core.calls.filter(([name]) => name === "path_open")).toHaveLength(1);
      expect(frames).toEqual([]);
    });
  });

  it("follows the machine's advertised paths: withdraws stale ones and adds new kinds", async () => {
    await withSockets(async () => {
      let latest: Array<{ kind: "direct" | "tailscale" | "relay"; endpoint: string }> = [
        { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
      ];
      const listeners = new Set<() => void>();
      start({
        remote: {
          ...remote(latest, "test.latest", () => latest),
          watchPaths: (listener) => {
            listeners.add(listener);
            return () => listeners.delete(listener);
          },
        },
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      const lan = FakeSocket.instances[0] as FakeSocket;
      lan.accept();

      // The LAN address is withdrawn and a Tailscale address appears.
      latest = [{ kind: "tailscale", endpoint: "ws://100.64.0.9:47810/secure" }];
      for (const listener of listeners) listener();
      expect(core.calls).toContainEqual(["remove_path", 0, expect.any(Number)]);
      expect(core.calls).toContainEqual(["add_path", "tailscale", "ws://100.64.0.9:47810/secure"]);
      expect(lan.readyState).toBe(FakeSocket.CLOSED);
      expect(FakeSocket.opened).toEqual([
        "ws://192.168.1.20:47810/secure",
        "ws://100.64.0.9:47810/secure",
      ]);

      // A re-dial of the withdrawn path does nothing.
      (core.callbacks.redial as (index: number) => void)(0);
      await flush();
      expect(FakeSocket.instances).toHaveLength(2);
    });
  });

  it("opens the LAN path at once while the relay URL is still being minted", async () => {
    await withSockets(async () => {
      start({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.slow-mint",
        ),
        // A token refresh that never answers.
        mintRelayUrl: () => new Promise<string | null>(() => undefined),
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      expect(FakeSocket.opened).toEqual(["ws://192.168.1.20:47810/secure"]);
    });
  });

  it("keeps a failed relay mint eligible for a later re-dial", async () => {
    await withSockets(async () => {
      let mints = 0;
      start({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.mint-retry",
        ),
        mintRelayUrl: async () => {
          mints += 1;
          if (mints === 1) throw new RelayMintError("network");
          return "wss://relay.invalid/relay";
        },
      });
      await waitFor(() => cores.length === 1 && mints === 1);
      await flush();
      const core = cores[0] as FakeCore;
      expect(core.calls).toContainEqual(["path_closed", 1, expect.any(String), expect.any(Number)]);
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      (core.callbacks.redial as (index: number) => void)(1);
      await waitFor(() => FakeSocket.opened.includes("wss://relay.invalid/relay?binary=1"));
    });
  });

  it("dials the machine's current addresses on a fresh restart, not the ones it started with", async () => {
    await withSockets(async () => {
      secrets.store.set(
        "test.fresh-latest",
        JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) }),
      );
      let latest: Array<{ kind: "direct" | "tailscale" | "relay"; endpoint: string }> = [
        { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
      ];
      start({
        remote: remote(latest, "test.fresh-latest", () => latest),
      });
      await waitFor(() => cores.length === 1);
      // The machine moved before the daemon refused the stale ticket.
      latest = [
        { kind: "direct", endpoint: "ws://192.168.1.77:47810/secure" },
        { kind: "direct", endpoint: "ws://192.168.1.77:47810/secure" },
      ];
      ((cores[0] as FakeCore).callbacks.closed as (reason: string) => void)("session expired");
      await waitFor(() => cores.length === 2);
      expect(cores[1]?.config.paths).toEqual([
        { kind: "direct", endpoint: "ws://192.168.1.77:47810/secure" },
      ]);
      expect(FakeSocket.opened.at(-1)).toBe("ws://192.168.1.77:47810/secure");
    });
  });

  it("ignores a late close from a socket a fresh restart replaced", async () => {
    await withSockets(async () => {
      secrets.store.set(
        "test.late-close",
        JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) }),
      );
      const { frames } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.late-close",
        ),
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const refused = FakeSocket.instances[0] as FakeSocket;
      const first = cores[0] as FakeCore;
      (first.callbacks.closed as (reason: string) => void)("session expired");
      await waitFor(() => FakeSocket.instances.length === 2);
      const second = cores[1] as FakeCore;

      // The refused socket's close arrives after the replacement exists.
      refused.onclose?.({ reason: "" });
      expect(second.calls.filter(([name]) => name === "path_closed")).toEqual([]);
      expect(frames).toEqual([]);
      (FakeSocket.instances[1] as FakeSocket).accept();
      expect(second.calls.filter(([name]) => name === "path_open")).toHaveLength(1);
    });
  });

  it("mints a fresh relay URL and connection id for every relay socket", async () => {
    await withSockets(async () => {
      let mints = 0;
      start({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.relay-redial"),
        mintRelayUrl: async () => {
          mints += 1;
          return `wss://relay.invalid/relay?attempt=${mints}`;
        },
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const core = cores[0] as FakeCore;
      // The status label never carries the minted URL's token.
      expect(core.config.paths?.[0]?.endpoint).toBe("relay");
      const first = FakeSocket.instances[0] as FakeSocket;
      first.accept();
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));

      (core.callbacks.redial as (index: number) => void)(0);
      await waitFor(() => FakeSocket.instances.length === 2);
      const second = FakeSocket.instances[1] as FakeSocket;
      second.accept();
      expect(FakeSocket.opened).toEqual([
        "wss://relay.invalid/relay?attempt=1&binary=1",
        "wss://relay.invalid/relay?attempt=2&binary=1",
      ]);
      const connId = (socket: FakeSocket) =>
        (JSON.parse(String(socket.sent[0])) as { conn_id: string; kind: string }).conn_id;
      expect(JSON.parse(String(second.sent[0])).kind).toBe("open");
      expect(connId(second)).not.toBe(connId(first));
    });
  });

  it("hands redialNow to the core", async () => {
    await withSockets(async () => {
      const { transport } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.wake",
        ),
      });
      await waitFor(() => cores.length === 1);
      transport.redialNow();
      expect((cores[0] as FakeCore).calls.some(([name]) => name === "redial_now")).toBe(true);
    });
  });
});

describe("secure transport admission confirmed beside the dial (ADR-113)", () => {
  const lan = { kind: "direct" as const, endpoint: "ws://192.168.1.20:47810/secure" };

  it("dials before Connect answers, and stays when Connect says the machine is on", async () => {
    await withSockets(async () => {
      let confirm: (ok: boolean) => void = () => undefined;
      const { transport, frames } = start({
        remote: remote([lan], "test.confirm.on"),
        admit: async () => true,
        confirmAdmission: () =>
          new Promise<boolean>((resolve) => {
            confirm = resolve;
          }),
      });
      await waitFor(() => FakeSocket.opened.length === 1);
      confirm(true);
      await flush();
      expect(frames).toEqual([]);
      transport.close();
    });
  });

  it("opens nothing when Connect's refusal arrives before the paths are dialed", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote([lan], "test.confirm.early"),
        admit: async () => true,
        confirmAdmission: async () => false,
      });
      await waitFor(() => frames.length === 1);
      await flush();
      expect(frames[0]).toMatchObject({ code: 4403, error: { kind: "relayHostDisabled" } });
      expect(FakeSocket.instances).toEqual([]);
      expect(cores).toEqual([]);
    });
  });

  it("leaves a machine Connect says was switched off while the optimistic dial is in flight", async () => {
    await withSockets(async () => {
      let confirm: (ok: boolean) => void = () => undefined;
      const { frames, opened } = start({
        remote: remote([lan], "test.confirm.off"),
        admit: async () => true,
        confirmAdmission: () =>
          new Promise<boolean>((resolve) => {
            confirm = resolve;
          }),
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();

      confirm(false);
      await waitFor(() => frames.length === 1);
      expect(frames[0]).toMatchObject({ code: 4403, error: { kind: "relayHostDisabled" } });
      expect(socket.readyState).toBe(FakeSocket.CLOSED);
      expect(opened()).toBe(0);
    });
  });
});

describe("secure transport on resume (ADR-113)", () => {
  const lan = { kind: "direct" as const, endpoint: "ws://192.168.1.20:47810/secure" };
  const online = (states: string[]) =>
    JSON.stringify({
      session_id: "11".repeat(16),
      state: "online",
      active: lan,
      candidates: states.map((state) => ({ ...lan, state, rtt_ms: null, encrypted: true })),
      switched: false,
      detail: null,
    });

  /** An established LAN session whose socket is open; fake timers on. */
  async function established(key: string) {
    vi.useFakeTimers();
    const started = start({ remote: remote([lan], key) });
    await waitFor(() => FakeSocket.instances.length === 1);
    const core = cores[0] as FakeCore;
    const old = FakeSocket.instances[0] as FakeSocket;
    old.accept();
    (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
    (core.callbacks.status as (json: string) => void)(online(["active"]));
    await flush();
    return { ...started, core, old };
  }

  const answer = (socket: FakeSocket) => socket.onmessage?.({ data: new ArrayBuffer(8) });
  const added = (core: FakeCore) => core.calls.filter(([name]) => name === "add_path");
  it("counts only packets the engine accepts on the active path, until its timeout", async () => {
    await withSockets(async () => {
      const { transport, core, old } = await established("test.path.fresh");
      try {
        expect(transport.relayOnly).toBe(false);
        expect(transport.hasFreshPacket()).toBe(false);
        answer(old);
        expect(transport.hasFreshPacket()).toBe(true);
        await vi.advanceTimersByTimeAsync(1_501);
        expect(transport.hasFreshPacket()).toBe(false);
        core.onReceive = () => {
          throw new Error("bad packet");
        };
        answer(old);
        expect(transport.hasFreshPacket()).toBe(false);
      } finally {
        transport.close();
        vi.useRealTimers();
      }
    });
  });

  it("says the device slept when the wall clock jumped between two ticks in view (ADR-297)", async () => {
    await withSockets(async () => {
      let visibility: DocumentVisibilityState = "visible";
      vi.stubGlobal("document", {
        get visibilityState() {
          return visibility;
        },
      });
      try {
        const { transport, slept } = await established("test.slept");
        await vi.advanceTimersByTimeAsync(30_000);
        expect(slept()).toBe(0);

        // The lid was shut for a minute: no timer ran meanwhile.
        vi.setSystemTime(Date.now() + 60_000);
        await vi.advanceTimersByTimeAsync(HIDDEN_TICK_MS);
        expect(slept()).toBe(1);
        await vi.advanceTimersByTimeAsync(30_000);
        expect(slept()).toBe(1);

        // A hidden page's timers are held back by the browser, asleep or not.
        visibility = "hidden";
        await vi.advanceTimersByTimeAsync(HIDDEN_TICK_MS * 2);
        vi.setSystemTime(Date.now() + 60_000);
        await vi.advanceTimersByTimeAsync(HIDDEN_TICK_MS * 2);
        expect(slept()).toBe(1);
        transport.close();
      } finally {
        vi.useRealTimers();
        vi.unstubAllGlobals();
      }
    });
  });

  it("ticks the core fast only while frames move, slower when quiet or hidden", async () => {
    await withSockets(async () => {
      let visibility: DocumentVisibilityState = "visible";
      vi.stubGlobal("document", {
        get visibilityState() {
          return visibility;
        },
      });
      try {
        vi.useFakeTimers({
          toFake: [
            "setTimeout",
            "clearTimeout",
            "setInterval",
            "clearInterval",
            "Date",
            "performance",
          ],
        });
        const { transport, core } = await established("test.tick.idle");
        // Just set up: fast.
        expect(transport.tickDelayForTests()).toBe(50);

        // A quiet minute wakes the page at the idle rate, not 20 times a second.
        await vi.advanceTimersByTimeAsync(ACTIVE_TICK_WINDOW_MS);
        const before = core.ticks;
        await vi.advanceTimersByTimeAsync(60_000);
        expect(transport.tickDelayForTests()).toBe(IDLE_TICK_MS);
        expect(core.ticks - before).toBeLessThanOrEqual(60_000 / IDLE_TICK_MS + 1);

        // A frame out brings the fast tick back at once.
        transport.send("{}");
        expect(transport.tickDelayForTests()).toBe(50);
        await vi.advanceTimersByTimeAsync(ACTIVE_TICK_WINDOW_MS + IDLE_TICK_MS);
        expect(transport.tickDelayForTests()).toBe(IDLE_TICK_MS);

        // A frame in does too.
        (core.callbacks.frame as (value: string) => void)("{}");
        expect(transport.tickDelayForTests()).toBe(50);

        // A path the engine re-dials handshakes on the tick: fast at once,
        // and again when its socket opens.
        await vi.advanceTimersByTimeAsync(ACTIVE_TICK_WINDOW_MS + IDLE_TICK_MS);
        expect(transport.tickDelayForTests()).toBe(IDLE_TICK_MS);
        (core.callbacks.redial as (index: number) => void)(0);
        expect(transport.tickDelayForTests()).toBe(50);
        await vi.advanceTimersByTimeAsync(0);
        await vi.advanceTimersByTimeAsync(ACTIVE_TICK_WINDOW_MS + IDLE_TICK_MS);
        expect(transport.tickDelayForTests()).toBe(IDLE_TICK_MS);
        (FakeSocket.instances.at(-1) as FakeSocket).accept();
        expect(transport.tickDelayForTests()).toBe(50);

        // Hidden and quiet: slower still.
        visibility = "hidden";
        await vi.advanceTimersByTimeAsync(ACTIVE_TICK_WINDOW_MS + IDLE_TICK_MS);
        expect(transport.tickDelayForTests()).toBe(HIDDEN_TICK_MS);

        transport.close();
        expect(transport.tickDelayForTests()).toBeNull();
      } finally {
        vi.useRealTimers();
        vi.unstubAllGlobals();
      }
    });
  });

  it.each(["direct", "tailscale"] as const)(
    "retries a closed %s route during a continuous relay upload",
    async (kind) => {
      await withSockets(async () => {
        vi.useFakeTimers();
        let engineTime = 0;
        deadlineMode.fn = (now) => {
          engineTime = now;
          return now + 250;
        };
        const relay = { kind: "relay" as const, endpoint: "relay" };
        const { transport } = start({
          remote: remote([{ ...lan, kind }, relay], "test.standby-" + kind),
          mintRelayUrl: async () => "wss://relay.invalid/relay",
        });
        try {
          await waitFor(() => FakeSocket.instances.length === 2);
          const core = cores[0] as FakeCore;
          const direct = FakeSocket.instances[0] as FakeSocket;
          const socket = FakeSocket.instances[1] as FakeSocket;
          socket.accept();
          (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
          (core.callbacks.status as (json: string) => void)(
            JSON.stringify({ state: "online", active: relay, candidates: [] }),
          );
          direct.onclose?.({ reason: "unreachable" });
          // Simulate a relay packet flushed by WASM on each application send.
          const packet = core.callbacks.packet as (index: number, bytes: Uint8Array) => void;
          const chunk = new Uint8Array(32 * 1024);
          const write = () => {
            packet(1, chunk);
            transport.send(chunk);
          };
          write();
          const startTime = engineTime;
          await vi.advanceTimersByTimeAsync(2_050);
          expect(FakeSocket.instances).toHaveLength(3);
          FakeSocket.instances[2]?.onclose?.({ reason: "still down" });
          write();
          await vi.advanceTimersByTimeAsync(3_900);
          expect(FakeSocket.instances).toHaveLength(3);
          await vi.advanceTimersByTimeAsync(150);
          expect(FakeSocket.instances).toHaveLength(4);
          const recovered = FakeSocket.instances[3] as FakeSocket;
          expect(recovered.url).toContain(lan.endpoint);
          // The engine requests the same retry before the socket opens.
          (core.callbacks.redial as (index: number) => void)(0);
          await flush();
          expect(FakeSocket.instances).toHaveLength(4);
          expect(recovered.readyState).toBe(FakeSocket.CONNECTING);
          recovered.accept();
          expect(core.calls).toContainEqual(["path_open", 0, expect.any(Number)]);
          // One route completes its handshake. The other opens but never
          // answers. Only the silent route should lose its socket.
          const ready = kind === "direct";
          if (ready) {
            (core.callbacks.status as (json: string) => void)(
              JSON.stringify({
                state: "online",
                active: relay,
                candidates: [
                  { ...lan, state: "ready" },
                  { ...relay, state: "active" },
                ],
              }),
            );
          }
          write();
          await vi.advanceTimersByTimeAsync(10_050);
          expect(recovered.readyState).toBe(ready ? FakeSocket.OPEN : FakeSocket.CLOSED);
          expect(engineTime - startTime).toBeLessThan(250);
          expect(core.calls.some(([name]) => name === "redial_now")).toBe(false);
          expect(socket.readyState).toBe(FakeSocket.OPEN);
        } finally {
          transport.close();
          deadlineMode.fn = null;
          vi.useRealTimers();
        }
      });
    },
  );

  it("sleeps until wasm.next_deadline instead of polling at the idle interval", async () => {
    await withSockets(async () => {
      try {
        vi.useFakeTimers({
          toFake: [
            "setTimeout",
            "clearTimeout",
            "setInterval",
            "clearInterval",
            "Date",
            "performance",
          ],
        });
        let relativeDeadline: number | undefined = 5_000;
        deadlineMode.fn = (now: number) =>
          relativeDeadline === undefined ? undefined : now + relativeDeadline;

        const { transport, core, old } = await established("test.tick.deadline");
        // Just set up, it still ticks every 50 ms, as it always did, so the
        // engine's races (wake probes, path switches) run on time.
        expect(transport.tickDelayForTests()).toBe(50);
        // Packets every 10 ms do not push that tick back.
        const beforeBurst = core.ticks;
        for (let i = 0; i < 5; i += 1) {
          await vi.advanceTimersByTimeAsync(10);
          answer(old);
        }
        expect(core.ticks - beforeBurst).toBeGreaterThanOrEqual(1);

        // Quiet for longer than the active window, it sleeps on the engine's
        // deadline: over 60 seconds it wakes every 5 seconds (12 ticks), not
        // 4 times a second (240 ticks).
        await vi.advanceTimersByTimeAsync(10_000);
        expect(transport.tickDelayForTests()).toBe(5_000);
        const before = core.ticks;
        await vi.advanceTimersByTimeAsync(60_000);
        expect(core.ticks - before).toBe(12);

        // A frame going out brings the fast tick back; an earlier engine
        // deadline (a 40 ms delayed ack) still wins.
        relativeDeadline = 40;
        transport.send("{}");
        expect(transport.tickDelayForTests()).toBe(40);
        // A later target never pushes back a tick already due sooner.
        relativeDeadline = 5_000;
        transport.send("{}");
        expect(transport.tickDelayForTests()).toBe(40);
        await vi.advanceTimersByTimeAsync(40);
        expect(transport.tickDelayForTests()).toBe(50);

        // With nothing due and nothing moving, it still ticks once a minute,
        // as the native client does, instead of never again.
        relativeDeadline = undefined;
        await vi.advanceTimersByTimeAsync(10_000);
        expect(transport.tickDelayForTests()).toBe(60_000);

        // A packet the engine refuses fails its path, which is re-dialed on
        // the next tick: that tick comes within 25 ms, and a good packet
        // arriving first does not push it back.
        relativeDeadline = 5_000;
        await vi.advanceTimersByTimeAsync(60_000);
        expect(transport.tickDelayForTests()).toBe(5_000);
        core.onReceive = () => {
          throw new Error("bad packet");
        };
        const beforeBad = core.ticks;
        answer(old);
        expect(transport.tickDelayForTests()).toBeLessThanOrEqual(25);
        delete core.onReceive;
        answer(old);
        expect(transport.tickDelayForTests()).toBeLessThanOrEqual(25);
        await vi.advanceTimersByTimeAsync(25);
        expect(core.ticks - beforeBad).toBe(1);
        expect(transport.tickDelayForTests()).toBe(5_000);

        transport.close();
      } finally {
        deadlineMode.fn = null;
        vi.useRealTimers();
      }
    });
  });

  it("dials nothing more when the socket answers within 40 ms (30 ms)", async () => {
    await withSockets(async () => {
      try {
        const { transport, core, old } = await established("test.resume.30");
        transport.resume();
        expect(core.calls.some(([name]) => name === "redial_now")).toBe(true);
        await vi.advanceTimersByTimeAsync(30);
        answer(old);
        await vi.advanceTimersByTimeAsync(500);
        expect(added(core)).toEqual([]);
        expect(FakeSocket.instances).toHaveLength(1);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("dials a replacement at 40 ms on the local network and withdraws the old socket once the replacement carries the session", async () => {
    await withSockets(async () => {
      try {
        const { transport, core, old, frames } = await established("test.resume.dead");
        transport.resume();
        await vi.advanceTimersByTimeAsync(39);
        expect(added(core)).toEqual([]);
        await vi.advanceTimersByTimeAsync(1);
        expect(added(core)).toEqual([["add_path", "direct", lan.endpoint]]);
        expect(FakeSocket.instances).toHaveLength(2);
        const replacement = FakeSocket.instances[1] as FakeSocket;
        expect(replacement.url).toBe(lan.endpoint);
        replacement.accept();
        expect(core.calls).toContainEqual(["path_open", 1, expect.any(Number)]);

        // The engine moved the session to the replacement.
        (core.callbacks.status as (json: string) => void)(online(["ready", "active"]));
        await flush();
        expect(core.calls).toContainEqual(["remove_path", 0, expect.any(Number)]);
        expect(old.readyState).toBe(FakeSocket.CLOSED);
        expect(replacement.readyState).toBe(FakeSocket.OPEN);
        expect(frames).toEqual([]);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("withdraws the replacement when the old socket answers before the replacement's Welcome", async () => {
    await withSockets(async () => {
      try {
        const { transport, core, old } = await established("test.resume.200");
        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        const replacement = FakeSocket.instances[1] as FakeSocket;
        replacement.accept();
        await vi.advanceTimersByTimeAsync(50);
        answer(old);
        // The old socket answered its wake probe before the replacement
        // finished its Welcome, so the engine kept it and the replacement
        // joined as a standby. (Had the replacement's Welcome come first,
        // the engine would have moved the session: see multipath.rs.)
        (core.callbacks.status as (json: string) => void)(online(["active", "ready"]));
        await flush();
        expect(core.calls).toContainEqual(["remove_path", 1, expect.any(Number)]);
        expect(replacement.readyState).toBe(FakeSocket.CLOSED);
        expect(old.readyState).toBe(FakeSocket.OPEN);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("waits for a status that lists every live path before settling a race", async () => {
    await withSockets(async () => {
      try {
        const { transport, core } = await established("test.resume.partial");
        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        (FakeSocket.instances[1] as FakeSocket).accept();
        // One candidate for two live paths: positions name nothing yet.
        (core.callbacks.status as (json: string) => void)(online(["ready"]));
        await flush();
        expect(core.calls.some(([name]) => name === "remove_path")).toBe(false);
        (core.callbacks.status as (json: string) => void)(online(["active", "ready"]));
        await flush();
        expect(core.calls).toContainEqual(["remove_path", 1, expect.any(Number)]);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("withdraws the replacement when a third path takes the session mid-race", async () => {
    await withSockets(async () => {
      vi.useFakeTimers();
      try {
        const tailnet = { kind: "tailscale" as const, endpoint: "ws://100.64.0.9:47810/secure" };
        const { transport } = start({ remote: remote([lan, tailnet], "test.resume.third") });
        await waitFor(() => FakeSocket.instances.length === 2);
        const core = cores[0] as FakeCore;
        (FakeSocket.instances[0] as FakeSocket).accept();
        (FakeSocket.instances[1] as FakeSocket).accept();
        (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
        (core.callbacks.status as (json: string) => void)(online(["active", "ready"]));
        await flush();

        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        expect(added(core)).toHaveLength(1);
        const replacement = FakeSocket.instances[2] as FakeSocket;
        replacement.accept();
        // The tailnet path took the session while both race sockets were
        // only ready: the replacement was needed only beside the LAN path.
        (core.callbacks.status as (json: string) => void)(online(["ready", "active", "ready"]));
        await flush();
        expect(core.calls).toContainEqual(["remove_path", 2, expect.any(Number)]);
        expect(replacement.readyState).toBe(FakeSocket.CLOSED);

        // The race is over, so a later resume races again.
        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        expect(added(core)).toHaveLength(2);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("keeps one session through a resume during an in-flight send, sending it once", async () => {
    await withSockets(async () => {
      try {
        const { transport, core, frames } = await established("test.resume.send");
        transport.send("in-flight");
        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        (FakeSocket.instances[1] as FakeSocket).accept();
        (core.callbacks.status as (json: string) => void)(online(["ready", "active"]));
        await flush();
        // The send was handed to the session once; moving it to the new
        // socket is the session layer's job, never a second send.
        expect(core.calls.filter(([name]) => name === "send")).toHaveLength(1);
        expect(cores).toHaveLength(1);
        expect(frames).toEqual([]);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("ends a race whose route a machine-list refresh withdrew, so the next resume races again", async () => {
    await withSockets(async () => {
      vi.useFakeTimers();
      try {
        const tailnet = { kind: "tailscale" as const, endpoint: "ws://100.64.0.9:47810/secure" };
        let latest: Array<{ kind: "direct" | "tailscale" | "relay"; endpoint: string }> = [lan];
        const { transport } = start({ remote: remote([lan], "test.resume.moved", () => latest) });
        await waitFor(() => FakeSocket.instances.length === 1);
        const core = cores[0] as FakeCore;
        (FakeSocket.instances[0] as FakeSocket).accept();
        (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
        (core.callbacks.status as (json: string) => void)(online(["active"]));
        await flush();

        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        expect(added(core)).toHaveLength(1);

        // The machine moved to its tailnet address meanwhile.
        latest = [tailnet];
        (core.callbacks.redial as (index: number) => void)(0);
        await flush();
        expect(core.calls).toContainEqual(["remove_path", 0, expect.any(Number)]);
        expect(core.calls).toContainEqual(["remove_path", 1, expect.any(Number)]);
        const moved = {
          session_id: "11".repeat(16),
          state: "online",
          active: tailnet,
          candidates: [{ ...tailnet, state: "active", rtt_ms: null, encrypted: true }],
          switched: true,
          detail: null,
        };
        (core.callbacks.status as (json: string) => void)(JSON.stringify(moved));
        await flush();

        // The refresh added the tailnet path; the next resume races beside it.
        expect(added(core)).toHaveLength(2);
        transport.resume();
        await vi.advanceTimersByTimeAsync(150);
        expect(added(core)).toHaveLength(3);
        expect(added(core).at(-1)).toEqual(["add_path", "tailscale", tailnet.endpoint]);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  it("does not race before the session exists", async () => {
    await withSockets(async () => {
      vi.useFakeTimers();
      try {
        const { transport } = start({ remote: remote([lan], "test.resume.early") });
        await waitFor(() => cores.length === 1);
        transport.resume();
        await vi.advanceTimersByTimeAsync(1_000);
        expect(added(cores[0] as FakeCore)).toEqual([]);
        transport.close();
      } finally {
        vi.useRealTimers();
      }
    });
  });
});

describe("secure transport when the daemon refuses the device", () => {
  // 4401 and 4403 stop the client; anything else is tried again (ADR-297).
  it.each([
    // The daemon's answer to too many opens at once, among others: tried again.
    ["handshake failed", 1011],
    // The engine's words for a reason it does not know, such as `Busy` (7).
    ["peer rejected the path", 1011],
    ["device is not paired", 4401],
    ["device was revoked", 4403],
    // Its word for a session it ended: the next handshake says why.
    ["the daemon closed the session (0)", 1011],
  ])("closes %s with %i", async (reason, code) => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          `test.refused-${reason}`,
        ),
      });
      await waitFor(() => cores.length === 1);
      ((cores[0] as FakeCore).callbacks.closed as (reason: string) => void)(reason);
      await flush();
      expect(frames).toHaveLength(1);
      expect(frames[0]?.code).toBe(code);
    });
  });
});

describe("secure transport when the daemon refuses the resume", () => {
  it("starts a fresh session at once, without closing, when nobody saw it open", async () => {
    await withSockets(async () => {
      secrets.store.set(
        "test.expired",
        JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) }),
      );
      const { frames } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.expired",
        ),
      });
      await waitFor(() => cores.length === 1);
      expect(cores[0]?.config.resumeToken).toBe("44".repeat(32));

      const core = cores[0] as FakeCore;
      (core.callbacks.status as (json: string) => void)(status("offline", "session expired"));
      (core.callbacks.closed as (reason: string) => void)("session expired");
      await waitFor(() => cores.length === 2);

      expect(frames).toEqual([]);
      expect(cores[1]?.config.resumeToken).toBeUndefined();
      expect(cores[1]?.config.sessionId).toBe("00".repeat(16));
    });
  });

  it("closes for the client to reconnect once it had opened, and drops the ticket", async () => {
    await withSockets(async () => {
      secrets.store.set(
        "test.expired-open",
        JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) }),
      );
      const { frames } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.expired-open",
        ),
      });
      await waitFor(() => cores.length === 1);
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("55".repeat(32));
      await flush();
      (core.callbacks.closed as (reason: string) => void)("session expired");
      await flush();
      expect(frames).toHaveLength(1);
      expect(frames[0]?.code).toBe(1011);
      // The kind the client reconnects on at once, without its backoff.
      expect(frames[0]?.error?.kind).toBe("sessionExpired");
      expect(secrets.store.has("test.expired-open")).toBe(false);
      expect(cores).toHaveLength(1);
    });
  });
});

describe("secure transport and the relay", () => {
  it("keeps each machine's packets and close on its own path over a shared socket", async () => {
    await withSockets(async () => {
      const pool = new RelaySocketPool();
      const mintRelayUrl = vi.fn(async () => "wss://relay.invalid/relay");
      const dial = (machineId: string) =>
        start({
          remote: {
            ...remote([{ kind: "relay", endpoint: "relay" }], `test.shared.${machineId}`),
            machineId,
          },
          mintRelayUrl,
          relaySockets: () => pool,
        });
      const first = dial("first");
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      await waitFor(() => socket.sent.length === 1);
      const second = dial("second");
      await waitFor(() => socket.sent.length === 2);
      expect(mintRelayUrl).toHaveBeenCalledTimes(1);
      expect(FakeSocket.instances).toHaveLength(1);
      const a = JSON.parse(String(socket.sent[0])) as { conn_id: string };
      const b = JSON.parse(String(socket.sent[1])) as { conn_id: string };
      expect(a.conn_id).not.toBe(b.conn_id);

      const bytes = encodeBinaryRelayData(b.conn_id, Uint8Array.of(9));
      socket.onmessage?.({ data: bytes?.slice().buffer });
      expect(cores[0]?.calls.some(([name]) => name === "receive")).toBe(false);
      expect(cores[1]?.calls).toContainEqual(["receive", 0, Uint8Array.of(9), expect.any(Number)]);
      socket.onmessage?.({
        data: JSON.stringify({ type: "frame", frame: { conn_id: a.conn_id, kind: "close" } }),
      });
      expect(first.frames).toHaveLength(1);
      expect(second.frames).toEqual([]);
      expect(socket.readyState).toBe(FakeSocket.OPEN);
      second.transport.close();
      pool.retire();
    });
  });

  for (const withConnId of [true, false]) {
    it(`fails the relay path at once when the host is offline (${withConnId ? "with" : "without"} conn_id)`, async () => {
      await withSockets(async () => {
        const { frames, errors, transport } = start({
          remote: remote([{ kind: "relay", endpoint: "relay" }], `test.offline.${withConnId}`),
          mintRelayUrl: async () => "wss://relay.invalid/relay",
        });
        await waitFor(() => FakeSocket.instances.length === 1);
        const socket = FakeSocket.instances[0] as FakeSocket;
        socket.accept();
        const connId = (JSON.parse(String(socket.sent[0])) as { conn_id: string }).conn_id;

        // An error about another connection is not about this path.
        socket.onmessage?.({
          data: JSON.stringify({
            type: "error",
            conn_id: "someone-else",
            error: { code: "daemon_offline", message: "offline" },
          }),
        });
        expect(frames).toEqual([]);

        socket.onmessage?.({
          data: JSON.stringify({
            type: "error",
            ...(withConnId ? { conn_id: connId } : {}),
            error: { code: withConnId ? "peer_offline" : "daemon_offline", message: "offline" },
          }),
        });
        expect((cores[0] as FakeCore).calls.some(([name]) => name === "path_closed")).toBe(true);
        expect(errors.some((error) => error.kind === "relayHostOffline")).toBe(true);
        // Its only path is gone before a session existed: the attempt ends
        // and says why, instead of waiting out a 10 s handshake.
        expect(frames).toHaveLength(1);
        expect(frames[0]?.error?.kind).toBe("relayHostOffline");
        expect(transport.relayOnly).toBe(true);
      });
    });
  }

  it("fails the relay path at once when the relay refuses its open under its conn_id", async () => {
    await withSockets(async () => {
      start({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.open-refused",
        ),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 2);
      const relay = FakeSocket.instances.find((socket) => socket.url.startsWith("wss:"));
      relay?.accept();
      const connId = (JSON.parse(String(relay?.sent[0])) as { conn_id: string }).conn_id;
      relay?.onmessage?.({
        data: JSON.stringify({
          type: "error",
          conn_id: connId,
          error: { code: "relay_backpressure", message: "busy" },
        }),
      });
      const core = cores[0] as FakeCore;
      expect(core.calls.filter(([name]) => name === "path_closed")).toEqual([
        ["path_closed", 1, "relay refused the open", expect.any(Number)],
      ]);
    });
  });

  it("keeps a session through a non-fatal relay error such as backpressure", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.backpressure"),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      socket.onmessage?.({
        data: JSON.stringify({
          type: "error",
          error: { code: "relay_backpressure", message: "slow" },
        }),
      });
      expect((cores[0] as FakeCore).calls.some(([name]) => name === "path_closed")).toBe(false);
      expect(frames).toEqual([]);
    });
  });

  it("keeps a live path through an older relay's backpressure that names its conn_id", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.old-relay-backpressure"),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      const connId = (JSON.parse(String(socket.sent[0])) as { conn_id: string }).conn_id;
      // A 2.1.x relay scopes a dropped data frame's backpressure to the path.
      socket.onmessage?.({
        data: JSON.stringify({
          type: "error",
          conn_id: connId,
          error: { code: "relay_backpressure", message: "slow" },
        }),
      });
      expect(core.calls.some(([name]) => name === "path_closed")).toBe(false);
      expect(frames).toEqual([]);
    });
  });

  it("reads binary data frames and sends its own in binary only once the relay has", async () => {
    await withSockets(async () => {
      start({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.relay-binary"),
        mintRelayUrl: async () => "wss://relay.invalid/relay?access_token=t",
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      // The socket asks for binary data frames on the minted URL.
      expect(socket.url).toBe("wss://relay.invalid/relay?access_token=t&binary=1");
      socket.accept();
      const core = cores[0] as FakeCore;
      const open = JSON.parse(String(socket.sent[0])) as { conn_id: string; kind: string };
      expect(open.kind).toBe("open");
      const packet = core.callbacks.packet as (index: number, bytes: Uint8Array) => void;

      // Until the relay has sent binary, our data goes as JSON: an older
      // relay refuses binary messages.
      packet(0, Uint8Array.of(1, 2, 3));
      const json = JSON.parse(String(socket.sent.at(-1))) as { kind: string; payload: string };
      expect(json.kind).toBe("data");

      // A binary data frame for this socket reaches the engine as is.
      const incoming = encodeBinaryRelayData(open.conn_id, Uint8Array.of(9, 8, 7));
      socket.onmessage?.({ data: (incoming as Uint8Array).slice().buffer });
      const received = core.calls.filter(([name]) => name === "receive");
      expect(received).toHaveLength(1);
      expect(Array.from(received[0]?.[2] as Uint8Array)).toEqual([9, 8, 7]);

      // From then on our data goes in binary too.
      packet(0, Uint8Array.of(4, 5, 6));
      const sent = socket.sent.at(-1);
      expect(sent).toBeInstanceOf(Uint8Array);
      const decoded = decodeBinaryRelayData(sent as Uint8Array);
      expect(decoded?.connId).toBe(open.conn_id);
      expect(Array.from(decoded?.payload ?? [])).toEqual([4, 5, 6]);

      // Another connection's binary frame is not ours.
      const other = encodeBinaryRelayData("someone-else", Uint8Array.of(1));
      socket.onmessage?.({ data: (other as Uint8Array).slice().buffer });
      expect(core.calls.filter(([name]) => name === "receive")).toHaveLength(1);
    });
  });

  for (const [reason, kind] of [
    ["signed_out", "relaySignedOut"],
    ["network", "relayUnreachable"],
  ] as const) {
    it(`says ${kind} when the relay was the only way and its URL could not be minted`, async () => {
      await withSockets(async () => {
        const { frames } = start({
          remote: remote([{ kind: "relay", endpoint: "relay" }], `test.mint.${reason}`),
          mintRelayUrl: async () => {
            throw new RelayMintError(reason);
          },
        });
        await waitFor(() => frames.length === 1);
        expect(frames[0]?.error?.kind).toBe(kind);
        expect(FakeSocket.instances).toHaveLength(0);
      });
    });
  }
});

describe("secure transport failures that name a reason", () => {
  it("does not report a standby relay's trouble while another path carries the session", async () => {
    await withSockets(async () => {
      const { errors, frames } = start({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.standby",
        ),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 2);
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      (core.callbacks.status as (json: string) => void)(
        JSON.stringify({
          session_id: "11".repeat(16),
          state: "online",
          active: { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
          candidates: [],
          detail: null,
        }),
      );
      const relay = FakeSocket.instances.find((socket) => socket.url.startsWith("wss:"));
      relay?.accept();
      relay?.onmessage?.({
        data: JSON.stringify({ type: "error", error: { code: "daemon_offline", message: "x" } }),
      });
      expect(errors.some((error) => error.kind === "relayHostOffline")).toBe(false);

      // Later the LAN path dies too: the outage is not the relay's to explain.
      (core.callbacks.status as (json: string) => void)(status("offline"));
      await flush();
      expect(frames).toHaveLength(1);
      expect(frames[0]?.error?.kind).toBe("noSecurePath");
    });
  });

  it("forgets a relay failure once the relay accepts a socket again", async () => {
    await withSockets(async () => {
      let mints = 0;
      const { frames } = start({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.clear",
        ),
        mintRelayUrl: async () => {
          mints += 1;
          return `wss://relay.invalid/relay?${mints}`;
        },
      });
      await waitFor(() => FakeSocket.instances.length === 2);
      const core = cores[0] as FakeCore;
      const first = FakeSocket.instances.find((socket) =>
        socket.url.startsWith("wss:"),
      ) as FakeSocket;
      first.accept();
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      // Keep a direct candidate so the engine still owns the retry. Name
      // the relay as last active so a stale failure would reach the client.
      (core.callbacks.status as (json: string) => void)(
        JSON.stringify({
          state: "online",
          active: { kind: "relay", endpoint: "relay" },
          candidates: [],
        }),
      );
      first.onmessage?.({
        data: JSON.stringify({ type: "error", error: { code: "daemon_offline", message: "x" } }),
      });
      expect(frames).toEqual([]);
      (core.callbacks.redial as (index: number) => void)(1);
      await waitFor(() => FakeSocket.instances.length === 3);
      (FakeSocket.instances[2] as FakeSocket).accept();
      (core.callbacks.status as (json: string) => void)(status("offline", "grace"));
      await flush();
      expect(frames[0]?.error?.kind).toBe("noSecurePath");
    });
  });
});

describe("secure transport when the relay restarts", () => {
  const restart = (socket: FakeSocket) =>
    (socket.onclose as unknown as (event: { code: number; reason: string }) => void)({
      code: 1012,
      reason: "relay_restarting",
    });

  it("lets the engine retry a single offline refusal on an established relay-only session", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.offline-established"),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      socket.onmessage?.({
        data: JSON.stringify({ type: "error", error: { code: "daemon_offline" } }),
      });
      (core.callbacks.redial as (index: number) => void)(0);
      await flush();
      expect(frames).toEqual([]);
      expect(core.calls.some(([name]) => name === "path_closed")).toBe(true);
      expect(FakeSocket.instances).toHaveLength(2);
    });
  });

  it("keeps an established relay-only session open, degraded, for the engine to resume", async () => {
    await withSockets(async () => {
      const statuses: Array<{ state: string; detail: string | null }> = [];
      const frames: CloseFrame[] = [];
      const transport = createSecureTransportFactory({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.restart-established"),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      })({ url: "ws://daemon.test:47800/secure", token: null, attempt: 0 });
      transport.connect({
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: (frame) => frames.push(frame),
        onError: () => undefined,
        onTransportStatus: (next) => statuses.push({ state: next.state, detail: next.detail }),
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      (core.callbacks.status as (json: string) => void)(status("online"));
      // The engine reports the path down (no active path) as the relay closes.
      (core.callbacks.status as (json: string) => void)(status("degraded"));
      restart(socket);
      await flush();
      expect(core.calls.some(([name]) => name === "path_restarting")).toBe(true);
      expect(frames).toEqual([]);
      expect(statuses.at(-1)).toEqual({ state: "degraded", detail: "relay_restarting" });
    });
  });

  it("closes with 1012 / relayRestarting before a session exists when the relay was the only way", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote([{ kind: "relay", endpoint: "relay" }], "test.restart-only"),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      restart(socket);
      expect(frames).toHaveLength(1);
      expect(frames[0]?.code).toBe(1012);
      expect(frames[0]?.reason).toBe("relay_restarting");
      expect(frames[0]?.error?.kind).toBe("relayRestarting");
    });
  });

  it("keeps the stored resume ticket through a restart before the first Welcome", async () => {
    await withSockets(async () => {
      const ticket = JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) });
      secrets.store.set("test.restart-ticket", ticket);
      const options = {
        remote: remote([{ kind: "relay" as const, endpoint: "relay" }], "test.restart-ticket"),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      };
      const { frames } = start(options);
      await waitFor(() => FakeSocket.instances.length === 1);
      expect(cores[0]?.config.resumeToken).toBe("44".repeat(32));
      const socket = FakeSocket.instances[0] as FakeSocket;
      socket.accept();
      restart(socket);
      expect(frames[0]?.error?.kind).toBe("relayRestarting");
      expect(secrets.store.get("test.restart-ticket")).toBe(ticket);

      // The client reconnects: the next transport resumes the same session.
      start(options);
      await waitFor(() => cores.length === 2);
      expect(cores[1]?.config.resumeToken).toBe("44".repeat(32));
      expect(cores[1]?.config.sessionId).toBe("33".repeat(16));
    });
  });

  it("stays open, degraded with relay_restarting, while another path is still being dialed", async () => {
    await withSockets(async () => {
      const statuses: Array<{ state: string; detail: string | null }> = [];
      const transport = createSecureTransportFactory({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.restart-degraded",
        ),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      })({ url: "ws://daemon.test:47800/secure", token: null, attempt: 0 });
      const frames: CloseFrame[] = [];
      transport.connect({
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: (frame) => frames.push(frame),
        onError: () => undefined,
        onTransportStatus: (next) => statuses.push({ state: next.state, detail: next.detail }),
      });
      await waitFor(() => FakeSocket.instances.length === 2);
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      (core.callbacks.status as (json: string) => void)(status("degraded", "all paths failed"));
      const relay = FakeSocket.instances.find((socket) => socket.url.startsWith("wss:"));
      relay?.accept();
      restart(relay as FakeSocket);
      await flush();
      expect(frames).toEqual([]);
      expect(statuses.at(-1)).toEqual({ state: "degraded", detail: "relay_restarting" });
    });
  });

  it("shows nothing while another path carries the session", async () => {
    await withSockets(async () => {
      const { frames } = start({
        remote: remote(
          [
            { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
            { kind: "relay", endpoint: "relay" },
          ],
          "test.restart-standby",
        ),
        mintRelayUrl: async () => "wss://relay.invalid/relay",
      });
      await waitFor(() => FakeSocket.instances.length === 2);
      const core = cores[0] as FakeCore;
      (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
      (core.callbacks.status as (json: string) => void)(
        JSON.stringify({
          session_id: "11".repeat(16),
          state: "online",
          active: { kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" },
          candidates: [],
          detail: null,
        }),
      );
      const relay = FakeSocket.instances.find((socket) => socket.url.startsWith("wss:"));
      relay?.accept();
      restart(relay as FakeSocket);
      expect(frames).toEqual([]);
      expect(core.calls.some(([name]) => name === "path_restarting")).toBe(true);
    });
  });
});

describe("secure transport and the stored ticket", () => {
  it("keeps the ticket when a resume attempt's socket just drops", async () => {
    await withSockets(async () => {
      const ticket = JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) });
      secrets.store.set("test.drop-keeps", ticket);
      const options = {
        remote: remote(
          [{ kind: "direct" as const, endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.drop-keeps",
        ),
      };
      const { frames } = start(options);
      await waitFor(() => FakeSocket.instances.length === 1);
      (FakeSocket.instances[0] as FakeSocket).onclose?.({ reason: "" });
      expect(frames[0]?.error?.kind).toBe("allPathsClosed");
      expect(secrets.store.get("test.drop-keeps")).toBe(ticket);

      start(options);
      await waitFor(() => cores.length === 2);
      expect(cores[1]?.config.resumeToken).toBe("44".repeat(32));
    });
  });

  it("keeps no ticket once its account left this device (ADR-297)", async () => {
    await withSockets(async () => {
      let signedIn = true;
      start({
        remote: {
          ...remote([{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }], "test.left"),
          keepTicket: () => signedIn,
        },
      });
      await waitFor(() => cores.length === 1);
      const ticket = (cores[0] as FakeCore).callbacks.ticket as (token: string) => void;
      ticket("55".repeat(32));
      await flush();
      expect(secrets.store.get("test.left")).toContain("55".repeat(32));

      // Signed out in another tab, which took the ticket; the session goes on here.
      signedIn = false;
      secrets.store.delete("test.left");
      ticket("66".repeat(32));
      await flush();
      expect(secrets.store.has("test.left")).toBe(false);
    });
  });

  it("lets the engine's own close decide when it ends the session inside path_closed", async () => {
    await withSockets(async () => {
      secrets.store.set(
        "test.engine-first",
        JSON.stringify({ sessionId: "33".repeat(16), resumeToken: "44".repeat(32) }),
      );
      const { frames } = start({
        remote: remote(
          [{ kind: "direct", endpoint: "ws://192.168.1.20:47810/secure" }],
          "test.engine-first",
        ),
      });
      await waitFor(() => FakeSocket.instances.length === 1);
      const core = cores[0] as FakeCore;
      // The first close retries this ticket. The second expires it.
      core.onPathClosed = () => (core.callbacks.redial as (index: number) => void)(0);
      (FakeSocket.instances[0] as FakeSocket).onclose?.({ reason: "" });
      await waitFor(() => FakeSocket.instances.length === 2);
      expect(frames).toEqual([]);
      expect(cores).toHaveLength(1);
      core.onPathClosed = () =>
        (core.callbacks.closed as (reason: string) => void)("session expired");
      (FakeSocket.instances[1] as FakeSocket).onclose?.({ reason: "" });
      await waitFor(() => cores.length === 2);
      // Not an `allPathsClosed` close: a fresh session in place, no ticket.
      expect(frames).toEqual([]);
      expect(cores[1]?.config.resumeToken).toBeUndefined();
      // The refused ticket is gone from the stored session, not just unused.
      const stored = JSON.parse(secrets.store.get("test.engine-first") ?? "{}") as {
        resumeToken?: string | null;
      };
      expect(stored.resumeToken ?? null).toBeNull();
    });
  });
});
