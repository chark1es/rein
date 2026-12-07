import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import {
  peekSecret,
  prepareSecrets,
  rememberSecret,
  resetSecretStoreForTests,
  setSecret,
  takeBootLinkRefusal,
} from "./secrets";

/** A 32-byte hex key, made at runtime rather than written as a literal. */
function hexKey(seed: number): string {
  return Array.from({ length: 32 }, (_, index) =>
    ((seed + index * 7) % 256).toString(16).padStart(2, "0"),
  ).join("");
}

function directPairing(endpoint: string): string {
  return `rein://pair?e=${encodeURIComponent(endpoint)}&d=${hexKey(1)}&p=${hexKey(2)}`;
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

function hostedTab(href: string) {
  const replaceState = vi.fn();
  const url = new URL(href);
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    sessionStorage: memoryStorage(),
    history: { replaceState },
    location: { href, origin: url.origin, pathname: url.pathname, search: url.search },
    navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
  });
  return replaceState;
}

/** A fresh page load of the same tab: the store reads IndexedDB again. */
async function reload(href: string) {
  resetSecretStoreForTests();
  const replaceState = hostedTab(href);
  await prepareSecrets();
  return replaceState;
}

const PIN = "rein.secure.pin";
const PENDING = "rein.secure.pending";
const URI = "rein.secure.pairing-uri";
const TOKEN = "rein.token";

let idb: FakeIndexedDb;

beforeEach(() => {
  resetSecretStoreForTests();
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

const stored = () => [...(idb.rows("rein-secrets", "records")?.keys() ?? [])].sort();

describe("hosted web app: direct pairings it can never open (ADR-098)", () => {
  it("refuses a `?pair=` for a plain ws:// socket, strips it, keeps the pin and says so once", async () => {
    const pin = JSON.stringify({
      endpoint: "wss://atlas.example.ts.net",
      daemonPublic: hexKey(3),
      label: "atlas",
      relay: null,
    });
    hostedTab("https://relay.example/app/");
    await setSecret(PIN, pin);

    for (const endpoint of ["ws://192.168.1.20:47801", "ws://127.0.0.1:47801", "atlas:47801"]) {
      const pair = encodeURIComponent(directPairing(endpoint));
      const replaceState = await reload(`https://relay.example/app/t/abc?pair=${pair}&theme=dark`);
      expect(peekSecret(URI)).toBeNull();
      expect(peekSecret(PENDING)).toBeNull();
      expect(peekSecret(PIN)).toBe(pin);
      expect(stored()).toEqual([PIN]);
      // Stripped from the address bar all the same.
      expect(replaceState).toHaveBeenCalledOnce();
      const [, , url] = replaceState.mock.calls[0] as [unknown, unknown, string];
      expect(url).toBe("/app/t/abc?theme=dark");
      expect(takeBootLinkRefusal()).toBe(true);
      expect(takeBootLinkRefusal()).toBe(false);
    }

    // A clean reload: nothing pending, nothing to say.
    await reload("https://relay.example/app/t/abc");
    expect(peekSecret(URI)).toBeNull();
    expect(peekSecret(PIN)).toBe(pin);
    expect(takeBootLinkRefusal()).toBe(false);
  });

  it("takes a `?pair=` whose endpoint is wss://", async () => {
    const uri = directPairing("wss://atlas.example.ts.net");
    await reload(`https://relay.example/app/?pair=${encodeURIComponent(uri)}`);
    expect(peekSecret(URI)).toBe(uri);
    expect(takeBootLinkRefusal()).toBe(false);
  });

  it("refuses a `?token=` unless the page names a wss:// daemon", async () => {
    await reload("https://relay.example/app/?token=boot-token");
    expect(peekSecret(TOKEN)).toBeNull();
    expect(takeBootLinkRefusal()).toBe(true);

    await reload("https://relay.example/app/?token=boot-token&daemon=ws%3A%2F%2F10.0.0.2%3A47800");
    expect(peekSecret(TOKEN)).toBeNull();
    expect(takeBootLinkRefusal()).toBe(true);

    await reload(
      "https://relay.example/app/?token=boot-token&daemon=wss%3A%2F%2Fatlas.example%2Fws",
    );
    expect(peekSecret(TOKEN)).toBe("boot-token");
    expect(takeBootLinkRefusal()).toBe(false);
  });

  it("never stores a ws:// pairing, pending pairing or pin, whoever writes it", async () => {
    hostedTab("https://relay.example/app/");
    const good = directPairing("wss://atlas.example.ts.net");
    await setSecret(URI, good);
    await setSecret(URI, directPairing("ws://192.168.1.20:47801"));
    rememberSecret(URI, directPairing("ws://192.168.1.20:47801"));
    expect(peekSecret(URI)).toBe(good);

    const lanOnly = { endpoint: "192.168.1.20:47801", daemonPublic: hexKey(4), relay: null };
    await setSecret(PENDING, JSON.stringify(lanOnly));
    await setSecret(PIN, JSON.stringify(lanOnly));
    expect(peekSecret(PENDING)).toBeNull();
    expect(peekSecret(PIN)).toBeNull();

    // A relay standby the page can open is a path it can use.
    const withRelay = JSON.stringify({ ...lanOnly, relay: "wss://relay.example/relay" });
    await setSecret(PENDING, withRelay);
    expect(peekSecret(PENDING)).toBe(withRelay);
  });

  it("drops a ws:// pairing an earlier build saved and keeps the previous computer", async () => {
    const pin = JSON.stringify({
      endpoint: "https://atlas.example.ts.net",
      daemonPublic: hexKey(5),
      label: "atlas",
      relay: null,
    });
    const pending = JSON.stringify({
      endpoint: "ws://192.168.1.20:47801",
      daemonPublic: hexKey(6),
      psk: hexKey(7),
      label: null,
      relay: null,
    });
    const uri = directPairing("ws://192.168.1.20:47801");
    // What an earlier hosted build wrote, before the gate existed.
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    hostedTab("https://relay.example/app/");
    await setSecret(PIN, pin);
    await setSecret(PENDING, pending);
    await setSecret(URI, uri);
    await setSecret(TOKEN, "old-token");
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");

    await reload("https://relay.example/app/");
    expect(peekSecret(PENDING)).toBeNull();
    expect(peekSecret(URI)).toBeNull();
    expect(peekSecret(TOKEN)).toBeNull();
    expect(peekSecret(PIN)).toBe(pin);
    expect(stored()).toEqual([PIN]);
    // Dropping saved state is not a link the person just opened.
    expect(takeBootLinkRefusal()).toBe(false);
  });

  it("changes nothing outside the hosted build", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    const uri = directPairing("ws://192.168.1.20:47801");
    await reload(`http://127.0.0.1:47800/?pair=${encodeURIComponent(uri)}&token=boot-token`);
    expect(peekSecret(URI)).toBe(uri);
    expect(peekSecret(TOKEN)).toBe("boot-token");
    expect(takeBootLinkRefusal()).toBe(false);
  });
});
