/**
 * The secure transport's close and status contract (ADR-091), end to end
 * through the real `SecureTransport` into the real `ReinClient` and the
 * status model (ADR-092). The wasm engine is a stand-in that answers hello,
 * subscribe and list_hosts, and lets the test fire its callbacks.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import { ReinClient } from "./client";
import { diagnoseConnection, type RemoteConnectionFacts } from "./connectionStatus";
import { createSecureTransportFactory, RelayMintError } from "./secure";

const secrets = vi.hoisted(() => new Map<string, string>());

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: async (key: string) => secrets.get(key) ?? null,
  getSecretStrict: async (key: string) => secrets.get(key) ?? null,
  peekSecret: (key: string) => secrets.get(key) ?? null,
  setSecret: async (key: string, value: string) => {
    secrets.set(key, value);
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
  calls: string[];
};

const cores = vi.hoisted(() => [] as Core[]);

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect: () => {
    const core: Core = { callbacks: {}, calls: [] };
    cores.push(core);
    const on = (name: string) => (callback: (...args: never[]) => void) => {
      core.callbacks[name] = callback;
    };
    // Answers the client's requests the way a daemon would, through the
    // engine's frame callback.
    const answer = (bytes: Uint8Array, binary: boolean) => {
      if (binary) return;
      const frame = JSON.parse(new TextDecoder().decode(bytes)) as {
        id: number;
        body: { type: string };
      };
      const ok = (body: unknown) =>
        (core.callbacks.frame as (value: string) => void)(
          JSON.stringify({ kind: "response", id: frame.id, result: { Ok: body } }),
        );
      if (frame.body.type === "hello") {
        ok({
          type: "hello",
          protocol_version: 1,
          server_version: "test",
          device_id: "dev",
          daemon_machine_id: "machine",
          local_host: "host_atlas",
          hosts: [],
          daemon_timezone: "UTC",
        });
      } else if (frame.body.type === "subscribe") {
        ok({ type: "subscribed", replay_through: 0 });
      } else if (frame.body.type === "list_hosts") {
        ok({ type: "hosts", hosts: [] });
      }
    };
    let paths = 1;
    return {
      status_json: () => "{}",
      send: (bytes: Uint8Array, binary: boolean) => {
        core.calls.push("send");
        queueMicrotask(() => answer(bytes, binary));
      },
      tick: () => undefined,
      path_open: () => core.calls.push("path_open"),
      path_closed: () => core.calls.push("path_closed"),
      receive: () => undefined,
      redial_now: () => core.calls.push("redial_now"),
      remove_path: () => undefined,
      path_restarting: () => core.calls.push("path_restarting"),
      add_path: () => {
        paths += 1;
        return paths - 1;
      },
      on_packet: on("packet"),
      on_frame: on("frame"),
      on_status: on("status"),
      on_ticket: on("ticket"),
      on_redial: on("redial"),
      on_closed: on("closed"),
      close: () => core.calls.push("close"),
      free: () => undefined,
    };
  },
  generate_identity: () => "identity",
  parse_pairing: () => "{}",
}));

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
  onclose: ((event: { code?: number; reason: string }) => void) | null = null;

  constructor(readonly url: string) {
    FakeSocket.instances.push(this);
  }

  send(): void {}
  close(): void {
    this.readyState = FakeSocket.CLOSED;
  }
  accept(): void {
    this.readyState = FakeSocket.OPEN;
    this.onopen?.();
  }
}

const previousSocket = globalThis.WebSocket;

afterEach(() => {
  Object.defineProperty(globalThis, "WebSocket", {
    value: previousSocket,
    configurable: true,
    writable: true,
  });
  vi.useRealTimers();
});

async function flush(): Promise<void> {
  for (let index = 0; index < 50; index += 1) await Promise.resolve();
}

async function waitFor(condition: () => boolean): Promise<void> {
  for (let index = 0; index < 200; index += 1) {
    if (condition()) return;
    await flush();
    // A zero-delay reconnect is a timer, not a microtask.
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  throw new Error("condition was never met");
}

const status = (state: string, detail: string | null = null) =>
  JSON.stringify({ session_id: "11".repeat(16), state, active: null, candidates: [], detail });

const facts: RemoteConnectionFacts = {
  viaRelay: true,
  signedIn: true,
  deviceRemoved: false,
  hostOnline: null,
  hostLastSeenAt: null,
  relayReachable: null,
  approvalPending: false,
};

/** A client on a relay-only computer, through the real secure transport. */
function relayClient(sessionKey: string, mint?: () => Promise<string | null>): ReinClient {
  FakeSocket.instances.length = 0;
  cores.length = 0;
  Object.defineProperty(globalThis, "WebSocket", {
    value: FakeSocket,
    configurable: true,
    writable: true,
  });
  return new ReinClient({
    transportLabel: "encrypted",
    reconnect: { baseMs: 4_000, maxMs: 8_000, jitter: 0, maxAttempts: 4 },
    transportFactory: createSecureTransportFactory({
      remote: {
        daemonPublic: "aa".repeat(32),
        paths: [{ kind: "relay", endpoint: "relay" }],
        machineId: "machine",
        sessionKey,
      },
      mintRelayUrl: mint ?? (async () => "wss://relay.invalid/relay"),
    }),
  });
}

const restart = (socket: FakeSocket | undefined) =>
  socket?.onclose?.({ code: 1012, reason: "relay_restarting" });

/** Opens the session: the relay socket is accepted and the engine hands a ticket. */
async function establish(client: ReinClient): Promise<{ socket: FakeSocket; core: Core }> {
  client.start();
  await waitFor(() => FakeSocket.instances.length === 1);
  const socket = FakeSocket.instances[0] as FakeSocket;
  socket.accept();
  const core = cores[0] as Core;
  (core.callbacks.ticket as (token: string) => void)("22".repeat(32));
  (core.callbacks.status as (json: string) => void)(status("online"));
  await waitFor(() => client.getSnapshot().status === "online");
  return { socket, core };
}

describe("the secure transport's contract, end to end (ADR-091/092)", () => {
  it("a relay restart before a session exists: 1012 / relayRestarting, quiet, back in 0–3 s", async () => {
    const random = vi.spyOn(Math, "random").mockReturnValue(0.5);
    try {
      const client = relayClient("contract.restart-early");
      client.start();
      await waitFor(() => FakeSocket.instances.length === 1);
      const socket = FakeSocket.instances[0];
      socket?.accept();
      restart(socket);
      await flush();
      const snapshot = client.getSnapshot();
      expect(snapshot).toMatchObject({
        status: "degraded",
        attempt: 0,
        lastClose: { code: 1012, reason: "relay_restarting" },
        error: { client: { kind: "relayRestarting" } },
      });
      expect((snapshot.nextRetryAt ?? 0) - Date.now()).toBeLessThanOrEqual(1_500);
      expect(diagnoseConnection({ snapshot, deviceOnline: true, remote: facts })).toMatchObject({
        reason: "relay_restarting",
        severity: "transient",
      });
      client.stop();
    } finally {
      random.mockRestore();
    }
  });

  it("a relay restart on an established session: degraded with relay_restarting, then online", async () => {
    const client = relayClient("contract.restart-established");
    const { socket, core } = await establish(client);
    (core.callbacks.status as (json: string) => void)(status("degraded"));
    restart(socket);
    await flush();
    let snapshot = client.getSnapshot();
    expect(snapshot).toMatchObject({ status: "degraded", transportDetail: "relay_restarting" });
    expect(diagnoseConnection({ snapshot, deviceOnline: true, remote: facts })).toMatchObject({
      reason: "relay_restarting",
    });
    // The session is kept: no new socket, no new engine.
    expect(cores).toHaveLength(1);

    (core.callbacks.status as (json: string) => void)(status("online"));
    await flush();
    snapshot = client.getSnapshot();
    expect(snapshot).toMatchObject({ status: "online", transportDetail: null });
    expect(diagnoseConnection({ snapshot, deviceOnline: true, remote: facts })).toBeNull();
    client.stop();
  });

  it("retries daemon_offline during a restart and parks only after persistent refusals", async () => {
    const client = relayClient("contract.restart-refused");
    const { socket, core } = await establish(client);
    vi.useFakeTimers();
    try {
      (core.callbacks.status as (json: string) => void)(status("degraded"));
      restart(socket);
      await flush();
      const refuseRedial = async (delay: number) => {
        await vi.advanceTimersByTimeAsync(delay);
        const before = FakeSocket.instances.length;
        (core.callbacks.redial as (index: number) => void)(0);
        await flush();
        expect(FakeSocket.instances).toHaveLength(before + 1);
        const retry = FakeSocket.instances[before] as FakeSocket;
        retry.accept();
        retry.onmessage?.({
          data: JSON.stringify({ type: "error", error: { code: "daemon_offline" } }),
        });
        await flush();
      };

      await refuseRedial(1_500);
      expect(client.getSnapshot()).toMatchObject({ status: "degraded", nextRetryAt: null });
      expect(core.calls).toContain("path_closed");
      await refuseRedial(3_000);
      expect(client.getSnapshot().nextRetryAt).toBeNull();
      await refuseRedial(5_000);
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now() + 180_000);
      client.wakeForPresence();
      client.wakeForPresence();
      await flush();
      expect(cores).toHaveLength(2);
    } finally {
      client.stop();
    }
  });

  it("an expired session (1011 / sessionExpired) reconnects at once with a fresh engine", async () => {
    const client = relayClient("contract.expired");
    const { core } = await establish(client);
    (core.callbacks.closed as (reason: string) => void)("session expired");
    await flush();
    expect(client.getSnapshot()).toMatchObject({
      attempt: 0,
      lastClose: { code: 1011 },
      error: { client: { kind: "sessionExpired" } },
    });
    await waitFor(() => cores.length === 2);
    client.stop();
  });

  it("a relay URL that cannot be minted for a sign-out stops dialing and asks to sign in", async () => {
    const client = relayClient("contract.signed-out", async () => {
      throw new RelayMintError("signed_out");
    });
    client.start();
    await waitFor(() => client.getSnapshot().status === "offline");
    const snapshot = client.getSnapshot();
    expect(snapshot).toMatchObject({
      nextRetryAt: null,
      error: { client: { kind: "relaySignedOut" } },
    });
    expect(diagnoseConnection({ snapshot, deviceOnline: true, remote: facts })).toMatchObject({
      reason: "signed_out",
      severity: "blocked",
    });
    client.stop();
  });

  it("a relay URL that cannot be minted for the network blames rein-connect and retries", async () => {
    const client = relayClient("contract.unreachable", async () => {
      throw new RelayMintError("network");
    });
    client.start();
    await waitFor(() => client.getSnapshot().status === "degraded");
    const snapshot = client.getSnapshot();
    expect(snapshot.error).toMatchObject({ client: { kind: "relayUnreachable" } });
    expect(snapshot.nextRetryAt).not.toBeNull();
    expect(diagnoseConnection({ snapshot, deviceOnline: true, remote: facts })).toMatchObject({
      reason: "relay_unavailable",
      hop: "relay",
    });
    client.stop();
  });
});
