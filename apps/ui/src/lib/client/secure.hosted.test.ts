import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createSecureTransportFactory } from "./secure";

/**
 * The secure client in the hosted web app (ADR-098): a pairing whose only
 * path is a plain `ws://` socket is never saved as pending and never dialed,
 * and the computer paired before stays the one in use.
 */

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

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: secrets.getSecret,
  getSecretStrict: secrets.getSecret,
  peekSecret: secrets.peekSecret,
  setSecret: secrets.setSecret,
  forgetSecret: secrets.forgetSecret,
  onSecretNotSaved: () => () => undefined,
  onSecretSaved: () => () => undefined,
}));

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/lib/store/cache/instance", () => ({ leaveReplacedPairing: async () => undefined }));

const cores = vi.hoisted(() => [] as Array<{ paths: Array<{ endpoint: string }> }>);

vi.mock("@/gen/transport-wasm/rein_transport_wasm", async () => {
  const { fakeParsePairing } = await import("@/test/directPairingWasm");
  return {
    connect: (json: string) => {
      cores.push(JSON.parse(json));
      const ignore = () => undefined;
      return {
        status_json: () => "{}",
        send: ignore,
        tick: ignore,
        path_open: ignore,
        path_closed: ignore,
        receive: ignore,
        redial_now: ignore,
        remove_path: ignore,
        path_restarting: ignore,
        add_path: () => 0,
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
    parse_pairing: fakeParsePairing,
  };
});

class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly opened: string[] = [];
  readyState = FakeSocket.CONNECTING;
  binaryType = "blob";
  onopen: (() => void) | null = null;
  onmessage: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;
  constructor(readonly url: string) {
    FakeSocket.opened.push(url);
  }
  send(): void {}
  close(): void {}
}

const hexKey = (seed: number) =>
  Array.from({ length: 32 }, (_, index) =>
    ((seed + index) % 256).toString(16).padStart(2, "0"),
  ).join("");

const pairing = (endpoint: string, psk = hexKey(2)) =>
  `rein://pair?e=${encodeURIComponent(endpoint)}&d=${hexKey(1)}&p=${psk}`;

async function settle(condition: () => boolean): Promise<void> {
  for (let index = 0; index < 400; index += 1) {
    if (condition()) return;
    await Promise.resolve();
  }
}

function connect(
  pairingUri: string,
  factory = createSecureTransportFactory({ pairing: pairingUri }),
) {
  const closes: Array<{ code: number }> = [];
  const errors: unknown[] = [];
  const transport = factory({
    url: "ws://127.0.0.1:47800/ws",
    token: null,
    attempt: 0,
  });
  transport.connect({
    onOpen: () => undefined,
    onMessage: () => undefined,
    onClose: (event) => closes.push(event),
    onError: (error) => errors.push(error),
  });
  return { transport, closes, errors };
}

beforeEach(() => {
  secrets.store.clear();
  cores.length = 0;
  FakeSocket.opened.length = 0;
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
  vi.stubGlobal("window", {
    location: { origin: "https://relay.example", href: "https://relay.example/app/", search: "" },
    navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  });
  vi.stubGlobal("WebSocket", FakeSocket);
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

describe("hosted secure client and a ws:// pairing (ADR-098)", () => {
  it("saves no pending pairing, dials nothing and says the browser is not paired", async () => {
    const { closes } = connect(pairing("ws://192.168.1.20:47801"));
    await settle(() => closes.length > 0);
    expect(closes[0]?.code).toBe(4401);
    expect(secrets.store.has("rein.secure.pending")).toBe(false);
    expect(cores).toHaveLength(0);
    expect(FakeSocket.opened).toEqual([]);
  });

  it("keeps dialing the computer it was paired with", async () => {
    const pin = {
      endpoint: "wss://atlas.example.ts.net",
      daemonPublic: hexKey(9),
      label: "atlas",
      relay: null,
    };
    secrets.store.set("rein.secure.pin", JSON.stringify(pin));
    const { transport } = connect(pairing("ws://192.168.1.20:47801"));
    await settle(() => cores.length > 0);
    expect(secrets.store.has("rein.secure.pending")).toBe(false);
    expect(secrets.store.get("rein.secure.pin")).toBe(JSON.stringify(pin));
    expect(cores[0]?.paths.map((path) => path.endpoint)).toEqual([
      "wss://atlas.example.ts.net/secure",
    ]);
    transport.close();
  });

  it("still takes a wss:// pairing", async () => {
    const { transport } = connect(pairing("wss://atlas.example.ts.net"));
    await settle(() => cores.length > 0);
    expect(secrets.store.has("rein.secure.pending")).toBe(true);
    expect(cores[0]?.paths.map((path) => path.endpoint)).toEqual([
      "wss://atlas.example.ts.net/secure",
    ]);
    transport.close();
  });
});

describe("a saved pairing URI the decoder refuses", () => {
  const PIN = {
    endpoint: "wss://atlas.example.ts.net",
    daemonPublic: hexKey(9),
    label: "atlas",
    relay: null,
  };
  // What an earlier build could have saved and boot would still select.
  const REFUSED: Record<string, string> = {
    "a truncated secret": pairing("wss://atlas.example.ts.net", hexKey(2).slice(0, 40)),
    "a short daemon key": `rein://pair?e=${encodeURIComponent("wss://atlas.example.ts.net")}&d=${hexKey(1).slice(0, 10)}&p=${hexKey(2)}`,
    garbage: `rein://pair?e=${encodeURIComponent("wss://atlas.example.ts.net")}`,
  };
  // Refused by the endpoint check before the decoder runs.
  const UNDIALABLE: Record<string, string> = {
    "wss:// with no host": pairing("wss://"),
    "a fragment": pairing("wss://atlas.example.ts.net/secure#notes"),
  };

  it.each(Object.entries({ ...REFUSED, ...UNDIALABLE }))(
    "is never dialed and the pinned computer is, for %s",
    async (_, uri) => {
      secrets.store.set("rein.secure.pin", JSON.stringify(PIN));
      secrets.store.set("rein.secure.pairing-uri", uri);
      const { transport, closes } = connect(uri);
      await settle(() => cores.length > 0);
      expect(closes).toEqual([]);
      expect(cores[0]?.paths.map((path) => path.endpoint)).toEqual([
        "wss://atlas.example.ts.net/secure",
      ]);
      expect(secrets.store.has("rein.secure.pending")).toBe(false);
      expect(secrets.store.get("rein.secure.pin")).toBe(JSON.stringify(PIN));
      transport.close();
    },
  );

  it.each(Object.entries(REFUSED))(
    "is forgotten, so a reload never replays it: %s",
    async (_, uri) => {
      secrets.store.set("rein.secure.pin", JSON.stringify(PIN));
      secrets.store.set("rein.secure.pairing-uri", uri);
      const { transport } = connect(uri);
      await settle(() => cores.length > 0);
      expect(secrets.store.has("rein.secure.pairing-uri")).toBe(false);
      transport.close();
    },
  );

  it("leaves a newer pairing saved since alone", async () => {
    const newer = pairing("wss://orion.example.ts.net");
    secrets.store.set("rein.secure.pin", JSON.stringify(PIN));
    secrets.store.set("rein.secure.pairing-uri", newer);
    const { transport } = connect(REFUSED["a truncated secret"] as string);
    await settle(() => cores.length > 0);
    expect(secrets.store.get("rein.secure.pairing-uri")).toBe(newer);
    transport.close();
  });

  it("with no computer paired before, says the browser is not paired", async () => {
    const uri = REFUSED["a truncated secret"] as string;
    secrets.store.set("rein.secure.pairing-uri", uri);
    const { closes } = connect(uri);
    await settle(() => closes.length > 0);
    expect(closes[0]?.code).toBe(4401);
    expect(secrets.store.has("rein.secure.pairing-uri")).toBe(false);
    expect(cores).toHaveLength(0);
  });

  it("outside the hosted build, says why once and then dials the pinned computer", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    const uri = REFUSED["a truncated secret"] as string;
    secrets.store.set("rein.secure.pin", JSON.stringify(PIN));
    secrets.store.set("rein.secure.pairing-uri", uri);
    const factory = createSecureTransportFactory({ pairing: uri });

    const first = connect(uri, factory);
    await settle(() => first.closes.length > 0);
    expect(first.errors).toEqual([expect.objectContaining({ kind: "invalidPairingCode" })]);
    expect(cores).toHaveLength(0);
    expect(secrets.store.has("rein.secure.pairing-uri")).toBe(false);

    // The client's next attempt, on the same options.
    const second = connect(uri, factory);
    await settle(() => cores.length > 0);
    expect(second.closes).toEqual([]);
    expect(cores[0]?.paths.map((path) => path.endpoint)).toEqual([
      "wss://atlas.example.ts.net/secure",
    ]);
    second.transport.close();
  });
});
