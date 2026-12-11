import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The transport for a rein-connect machine follows the machine's advertised
 * addresses while it runs (ADR-091): a machine-list refresh that withdraws
 * the LAN address and adds a Tailscale one reaches the live session.
 */

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: vi.fn(),
  restartConnection: vi.fn(),
  navigate: vi.fn(),
  onConnectionReady: () => () => undefined,
  getState: () => ({
    focus: null,
    elsewhere: {},
    connection: { status: "online" },
    ui: { route: { kind: "inbox" } },
  }),
}));

vi.mock("./switchGate", async (original) => ({
  ...(await original<typeof import("./switchGate")>()),
  machineAdmitted: async () => true,
  noteMachineRefused: () => undefined,
}));

const secrets = vi.hoisted(() => new Map<string, string>());

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: async (key: string) => secrets.get(key) ?? null,
  getSecretStrict: async (key: string) => secrets.get(key) ?? null,
  peekSecret: (key: string) => secrets.get(key) ?? null,
  setSecret: async (key: string, value: string) => {
    secrets.set(key, value);
  },
  deleteSecret: async (key: string) => {
    secrets.delete(key);
  },
  forgetSecret: (key: string) => {
    secrets.delete(key);
  },
  onSecretNotSaved: () => () => undefined,
  onSecretSaved: () => () => undefined,
}));

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));

type Core = {
  callbacks: Record<string, (...args: never[]) => void>;
  calls: unknown[][];
};
const cores = vi.hoisted(() => [] as Core[]);

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect: (json: string) => {
    const config = JSON.parse(json) as { paths: unknown[] };
    const core: Core = { callbacks: {}, calls: [] };
    cores.push(core);
    let paths = config.paths.length;
    const record =
      (name: string) =>
      (...args: unknown[]) => {
        core.calls.push([name, ...args]);
      };
    const on = (name: string) => (callback: (...args: never[]) => void) => {
      core.callbacks[name] = callback;
    };
    return {
      status_json: () => "{}",
      send: record("send"),
      tick: () => undefined,
      path_open: record("path_open"),
      path_closed: record("path_closed"),
      path_restarting: record("path_restarting"),
      remove_path: record("remove_path"),
      add_path: (kind: string, endpoint: string) => {
        core.calls.push(["add_path", kind, endpoint]);
        paths += 1;
        return paths - 1;
      },
      receive: record("receive"),
      redial_now: record("redial_now"),
      on_packet: on("packet"),
      on_frame: on("frame"),
      on_status: on("status"),
      on_ticket: on("ticket"),
      on_redial: on("redial"),
      on_closed: on("closed"),
      close: record("close"),
      free: () => undefined,
    };
  },
  generate_identity: () => "identity",
  parse_pairing: () => "{}",
}));

import { type ActiveRemote, writeActiveRemote } from "./active";
import { refresh } from "./remoteStore";
import { createRemoteTransportFactory } from "./remoteTransport";
import { setConnectClient } from "./session";

class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static readonly instances: FakeSocket[] = [];

  readyState = FakeSocket.CONNECTING;
  binaryType = "blob";
  onopen: (() => void) | null = null;
  onmessage: ((message: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: ((event: { reason: string }) => void) | null = null;

  constructor(readonly url: string) {
    FakeSocket.instances.push(this);
  }

  send(): void {}
  close(): void {
    this.readyState = FakeSocket.CLOSED;
  }
}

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

async function waitFor(condition: () => boolean): Promise<void> {
  for (let index = 0; index < 400; index += 1) {
    if (condition()) return;
    await Promise.resolve();
  }
  throw new Error("condition was never met");
}

const ACTIVE: ActiveRemote = {
  connectUrl: "http://relay.test",
  machineId: "machine-1",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: ["192.168.1.20:47810"],
  online: true,
  relay: false,
};

function machine(addresses: string[]) {
  return {
    id: "machine-1",
    name: "atlas",
    online: true,
    last_seen: null,
    daemon_device_id: "daemon-1",
    hosts: [],
    addresses,
  };
}

beforeEach(() => {
  FakeSocket.instances.length = 0;
  cores.length = 0;
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    addEventListener: vi.fn(),
    location: { origin: "https://app.test", pathname: "/", search: "", hash: "" },
  });
  vi.stubGlobal("WebSocket", FakeSocket);
});

afterEach(() => {
  setConnectClient(null);
  vi.unstubAllGlobals();
});

describe("a running remote session after a machine-list refresh", () => {
  it("withdraws the LAN path and dials the newly advertised Tailscale address", async () => {
    writeActiveRemote(ACTIVE);
    let listed = machine(["192.168.1.20:47810"]);
    setConnectClient({
      connectUrl: "http://relay.test",
      device: { id: "phone" },
      me: async () => ({
        user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
        devices: [{ id: "phone" }],
      }),
      machines: async () => [listed],
      linkedMachines: async () => ({ supported: true, machines: [listed] }),
      listPairings: async () => [],
      close: () => undefined,
    } as never);

    const transport = createRemoteTransportFactory()({
      url: "ws://unused.test",
      token: null,
      attempt: 0,
    });
    transport.connect({
      onOpen: () => undefined,
      onMessage: () => undefined,
      onClose: () => undefined,
      onError: () => undefined,
    });
    await waitFor(() => FakeSocket.instances.length === 1);
    const core = cores[0] as Core;
    (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
    const lan = FakeSocket.instances[0] as FakeSocket;
    expect(lan.url).toBe("ws://192.168.1.20:47810/secure");

    // The daemon moved: the LAN address is gone, a tailnet one appeared.
    listed = machine(["100.64.0.9:47810"]);
    await refresh();

    expect(core.calls).toContainEqual(["remove_path", 0, expect.any(Number)]);
    expect(core.calls).toContainEqual(["add_path", "tailscale", "ws://100.64.0.9:47810/secure"]);
    expect(lan.readyState).toBe(FakeSocket.CLOSED);
    expect(FakeSocket.instances.map((socket) => socket.url)).toEqual([
      "ws://192.168.1.20:47810/secure",
      "ws://100.64.0.9:47810/secure",
    ]);
    transport.close();
  });
});
