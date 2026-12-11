import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * A cold start dials the saved machine at once, on this device's last
 * answer for its switch, and hears Connect's own answer beside the dial
 * (ADR-113). Connect's machine read is given 800 ms of simulated latency;
 * before ADR-113 nothing was dialed until it answered.
 */

const restarts = vi.hoisted(() => ({ count: 0 }));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: vi.fn(),
  restartConnection: () => {
    restarts.count += 1;
  },
  navigate: vi.fn(),
  onConnectionReady: () => () => undefined,
  getState: () => ({
    focus: null,
    elsewhere: {},
    connection: { status: "online" },
    ui: { route: { kind: "inbox" } },
  }),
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

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect: (json: string) => {
    let paths = (JSON.parse(json) as { paths: unknown[] }).paths.length;
    const ignore = () => undefined;
    return {
      status_json: () => "{}",
      send: ignore,
      tick: ignore,
      path_open: ignore,
      path_closed: ignore,
      path_restarting: ignore,
      remove_path: ignore,
      add_path: () => {
        paths += 1;
        return paths - 1;
      },
      receive: ignore,
      redial_now: ignore,
      on_packet: ignore,
      on_frame: ignore,
      on_status: ignore,
      on_ticket: ignore,
      on_redial: ignore,
      on_closed: ignore,
      close: ignore,
      free: ignore,
    };
  },
  generate_identity: () => "identity",
  parse_pairing: () => "{}",
}));

import { type ActiveRemote, readActiveRemote, writeActiveRemote } from "./active";
import { refresh } from "./remoteStore";
import { createRemoteTransportFactory } from "./remoteTransport";
import { setConnectClient } from "./session";
import { restartSwitchGateForTests } from "./switchGate";

class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static readonly instances: Array<{ socket: FakeSocket; at: number }> = [];

  readyState = FakeSocket.CONNECTING;
  binaryType = "blob";
  onopen: (() => void) | null = null;
  onmessage: ((message: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: ((event: { reason: string }) => void) | null = null;

  constructor(readonly url: string) {
    FakeSocket.instances.push({ socket: this, at: Date.now() });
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

const CONNECT_LATENCY_MS = 800;

const ACTIVE: ActiveRemote = {
  connectUrl: "http://relay.test",
  machineId: "machine-1",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: ["192.168.1.20:47810"],
  online: true,
  relay: false,
};

function machine(mainOn: boolean) {
  return {
    id: "machine-1",
    name: "atlas",
    online: true,
    last_seen: null,
    daemon_device_id: "daemon-1",
    hosts: [{ id: "host-1", name: "atlas", kind: "host", distro: null, enabled: mainOn }],
    addresses: ["192.168.1.20:47810"],
  };
}

/** Connect, answering the machine read after {@link CONNECT_LATENCY_MS}. */
function slowConnect(mainOn: boolean) {
  const later = <T>(value: T) =>
    new Promise<T>((resolve) => setTimeout(() => resolve(value), CONNECT_LATENCY_MS));
  setConnectClient({
    connectUrl: "http://relay.test",
    device: { id: "phone" },
    me: () =>
      later({
        user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
        devices: [{ id: "phone" }],
      }),
    machines: () => later([machine(mainOn)]),
    linkedMachines: () => later({ supported: true, machines: [machine(mainOn)] }),
    listPairings: () => later([]),
    close: () => undefined,
  } as never);
}

type Close = { code: number; error?: { kind: string } };

/** The app's boot: the remote store reads Connect while the client dials. */
function coldStart(): { closes: Close[]; transport: { close: () => void } } {
  void refresh();
  const closes: Close[] = [];
  const transport = createRemoteTransportFactory()({
    url: "ws://unused.test",
    token: null,
    attempt: 0,
  });
  transport.connect({
    onOpen: () => undefined,
    onMessage: () => undefined,
    onClose: (frame) => closes.push(frame),
    onError: () => undefined,
  });
  return { closes, transport };
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.instances.length = 0;
  restarts.count = 0;
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    addEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
    location: { origin: "https://app.test", pathname: "/", search: "", hash: "" },
  });
  vi.stubGlobal("WebSocket", FakeSocket);
  restartSwitchGateForTests();
});

afterEach(() => {
  setConnectClient(null);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("a cold start with a saved machine (ADR-113)", () => {
  it("dials the LAN path at once instead of waiting for Connect's machine read", async () => {
    writeActiveRemote(ACTIVE);
    slowConnect(true);
    const startedAt = Date.now();
    const { closes, transport } = coldStart();

    await vi.advanceTimersByTimeAsync(0);
    expect(FakeSocket.instances.map(({ socket }) => socket.url)).toEqual([
      "ws://192.168.1.20:47810/secure",
    ]);
    // 0 ms of virtual time to the first dial; it was CONNECT_LATENCY_MS.
    expect((FakeSocket.instances[0]?.at ?? Infinity) - startedAt).toBe(0);

    await vi.advanceTimersByTimeAsync(CONNECT_LATENCY_MS);
    expect(closes).toEqual([]);
    expect(FakeSocket.instances[0]?.socket.readyState).not.toBe(FakeSocket.CLOSED);
    transport.close();
  });

  it("leaves a machine switched off elsewhere once the read says so, mid-dial", async () => {
    writeActiveRemote(ACTIVE);
    slowConnect(false);
    const { closes } = coldStart();

    await vi.advanceTimersByTimeAsync(0);
    expect(FakeSocket.instances).toHaveLength(1);

    await vi.advanceTimersByTimeAsync(CONNECT_LATENCY_MS);
    expect(closes).toHaveLength(1);
    expect(closes[0]).toMatchObject({ code: 4403, error: { kind: "relayHostDisabled" } });
    expect(FakeSocket.instances[0]?.socket.readyState).toBe(FakeSocket.CLOSED);
    // The same clean disconnect as a switch seen while connected.
    expect(readActiveRemote()).toBeNull();
  });

  it("still waits for Connect when this device last saw the machine switched off", async () => {
    window.localStorage.setItem("rein.remote.switched-off", JSON.stringify(["machine-1"]));
    restartSwitchGateForTests();
    writeActiveRemote(ACTIVE);
    slowConnect(true);
    const { closes, transport } = coldStart();

    await vi.advanceTimersByTimeAsync(CONNECT_LATENCY_MS - 1);
    expect(FakeSocket.instances).toHaveLength(0);

    // Switched back on elsewhere meanwhile: dialed once Connect says so.
    await vi.advanceTimersByTimeAsync(1);
    expect(FakeSocket.instances).toHaveLength(1);
    expect(closes).toEqual([]);
    transport.close();
  });
});
