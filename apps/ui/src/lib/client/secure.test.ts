import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it, vi } from "vitest";

import {
  createSecureTransportFactory,
  directEndpointUrl,
  ensureDeviceIdentity,
  kindForEndpoint,
  normalizeSecureUrl,
  noSecurePathClose,
  remoteSessionKey,
  rotateDeviceIdentity,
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
  };
});

const identities = vi.hoisted(() => ({ count: 0 }));

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: secrets.getSecret,
  peekSecret: secrets.peekSecret,
  setSecret: secrets.setSecret,
  forgetSecret: secrets.forgetSecret,
}));

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect: () => ({
    status_json: () => "{}",
    send: () => undefined,
    tick: () => undefined,
    path_open: () => undefined,
    path_closed: () => undefined,
    receive: () => undefined,
    on_packet: () => undefined,
    on_frame: () => undefined,
    on_status: () => undefined,
    on_ticket: () => undefined,
    on_closed: () => undefined,
    close: () => undefined,
    free: () => undefined,
  }),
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

  send(): void {}
  close(): void {
    this.readyState = FakeSocket.CLOSED;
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

      expect(FakeSocket.opened).toEqual(["wss://relay.invalid/second"]);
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
    // The side sessions' tickets (ADR-089) go with it.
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
