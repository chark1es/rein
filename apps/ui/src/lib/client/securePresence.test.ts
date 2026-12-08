import { describe, expect, it, vi } from "vitest";

import { onRelayPresence, type RelayPresence } from "./relayPresence";
import { createSecureTransportFactory } from "./secure";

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

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect: () => ({
    status_json: () => "{}",
    send: () => undefined,
    tick: () => undefined,
    path_open: () => undefined,
    path_closed: () => undefined,
    receive: () => undefined,
    redial_now: () => undefined,
    remove_path: () => undefined,
    path_restarting: () => undefined,
    add_path: () => 0,
    on_redial: () => undefined,
    on_packet: () => undefined,
    on_frame: () => undefined,
    on_status: () => undefined,
    on_ticket: () => undefined,
    on_closed: () => undefined,
    close: () => undefined,
    free: () => undefined,
  }),
  generate_identity: () => "identity",
  parse_pairing: () => "{}",
}));

/** A relay socket the test drives by hand. */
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

async function waitFor(condition: () => boolean): Promise<void> {
  for (let index = 0; index < 200; index += 1) {
    if (condition()) return;
    for (let tick = 0; tick < 50; tick += 1) await Promise.resolve();
  }
  throw new Error("condition was never met");
}

describe("the relay socket's presence pushes (ADR-092)", () => {
  it("are handed to the machine list instead of being dropped", async () => {
    const previous = globalThis.WebSocket;
    Object.defineProperty(globalThis, "WebSocket", {
      value: FakeSocket,
      configurable: true,
      writable: true,
    });
    const seen: RelayPresence[] = [];
    const stop = onRelayPresence((presence) => seen.push(presence));
    const errors: string[] = [];
    try {
      const transport = createSecureTransportFactory({
        remote: {
          daemonPublic: "aa".repeat(32),
          paths: [{ kind: "relay", endpoint: "wss://relay.invalid/relay" }],
          machineId: "m1",
          sessionKey: "test.session.presence",
        },
        mintRelayUrl: async () => "wss://relay.invalid/minted",
      })({ url: "ws://daemon.test:47800/secure", token: null, attempt: 0 });
      transport.connect({
        onOpen: () => undefined,
        onMessage: () => undefined,
        onClose: () => undefined,
        onError: (failure) => errors.push(failure.kind),
      });
      await waitFor(() => FakeSocket.instances.length === 1);

      FakeSocket.instances[0]?.onmessage?.({
        data: JSON.stringify({
          type: "presence",
          presence: { machine_id: "m2", online: false, last_seen: "2026-12-06T14:02:00Z" },
        }),
      });

      expect(seen).toEqual([
        {
          machineId: "m2",
          online: false,
          lastSeenAt: Date.parse("2026-12-06T14:02:00Z"),
          onlineSince: null,
        },
      ]);
      expect(errors).toEqual([]);
      transport.close();
    } finally {
      stop();
      Object.defineProperty(globalThis, "WebSocket", {
        value: previous,
        configurable: true,
        writable: true,
      });
    }
  });
});
