import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import {
  deleteSecret,
  forgetSecret,
  getSecret,
  peekSecret,
  prepareSecrets,
  rememberSecret,
  resetSecretStoreForTests,
  setSecret,
  takeBootDaemonLink,
  takeBootPairing,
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
const DAEMON_PAIRING = "rein.pairing";
const CREDENTIALS = "rein.remote.credentials";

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
  it("strips a `?pair=` and stores nothing until boot has decoded it", async () => {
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
      // Handed over once, for `preparePlatform` to decode (hostedPairBoot.test.ts).
      expect(takeBootPairing()).toBe(directPairing(endpoint));
      expect(takeBootPairing()).toBeNull();
    }

    // A clean reload: nothing pending, nothing handed over.
    await reload("https://relay.example/app/t/abc");
    expect(peekSecret(URI)).toBeNull();
    expect(peekSecret(PIN)).toBe(pin);
    expect(takeBootPairing()).toBeNull();
  });

  it("does not store even a `?pair=` whose endpoint is wss:// before it is decoded", async () => {
    const uri = directPairing("wss://atlas.example.ts.net");
    await reload(`https://relay.example/app/?pair=${encodeURIComponent(uri)}`);
    expect(peekSecret(URI)).toBeNull();
    expect(takeBootPairing()).toBe(uri);
  });

  it("never reads, writes or deletes the plaintext daemon token, whatever another tab opens", async () => {
    // Tab one: a computer pinned, signed in, and a daemon token row that some
    // earlier build left in the same database.
    const pin = JSON.stringify({
      endpoint: "wss://atlas.example.ts.net",
      daemonPublic: hexKey(8),
      label: "atlas",
      relay: null,
    });
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    hostedTab("https://relay.example/app/");
    await setSecret(TOKEN, "tab-one-token");
    await setSecret(DAEMON_PAIRING, JSON.stringify({ daemon: "wss://atlas/ws", token: "t" }));
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    await reload("https://relay.example/app/");
    await setSecret(PIN, pin);
    await setSecret(CREDENTIALS, "signed-in");
    const before = stored();
    expect(before).toEqual([DAEMON_PAIRING, CREDENTIALS, PIN, TOKEN]);

    // Tab one sees neither key, and nothing it does can change them.
    expect(peekSecret(TOKEN)).toBeNull();
    expect(await getSecret(DAEMON_PAIRING)).toBeNull();
    await setSecret(TOKEN, "overwritten");
    rememberSecret(TOKEN, "overwritten");
    await deleteSecret(TOKEN);
    forgetSecret(DAEMON_PAIRING);

    // Tab two, on the same storage: daemon bootstrap links and a plain load.
    const tabTwo = [
      "https://relay.example/app/t/abc?token=new-token&daemon=wss%3A%2F%2Fatlas.example%2Fws",
      "https://relay.example/app/?token=new-token&daemon=ws%3A%2F%2F10.0.0.2%3A47800",
      "https://relay.example/app/?token=new-token",
      "https://relay.example/app/?daemon=wss%3A%2F%2Fatlas.example%2Fws&theme=dark",
      "https://relay.example/app/",
    ];
    for (const href of tabTwo) {
      const replaceState = await reload(href);
      expect(peekSecret(TOKEN)).toBeNull();
      // Dropped from the address bar unread, with nothing to say about it.
      const url = new URL(href);
      if (url.searchParams.has("token") || url.searchParams.has("daemon")) {
        const [, , stripped] = replaceState.mock.calls[0] as [unknown, unknown, string];
        expect(stripped).not.toMatch(/token|daemon/);
      } else {
        expect(replaceState).not.toHaveBeenCalled();
      }
      expect(takeBootPairing()).toBeNull();

      // Tab one, reloaded: everything it had saved is as it was.
      await reload("https://relay.example/app/");
      expect(stored()).toEqual(before);
      expect(peekSecret(PIN)).toBe(pin);
      expect(peekSecret(CREDENTIALS)).toBe("signed-in");
    }

    // The rows themselves were never rewritten: a build that does use the
    // token still reads what it saved.
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    await reload("https://relay.example/app/");
    expect(peekSecret(TOKEN)).toBe("tab-one-token");
    expect(peekSecret(DAEMON_PAIRING)).toContain("wss://atlas/ws");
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
    // The daemon token is not the hosted app's to drop either (it never
    // touches it).
    expect(stored()).toEqual([PIN, TOKEN]);
    // Dropping saved state is not a link the person just opened.
    expect(takeBootPairing()).toBeNull();
  });

  it("outside the hosted build, stores no link token either and hands `?pair=` over unstored", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    const uri = directPairing("ws://192.168.1.20:47801");
    await reload(`http://127.0.0.1:47800/?pair=${encodeURIComponent(uri)}&token=boot-token`);
    // A browser tab never stores a `?token=` from its address bar (ADR-230),
    // and one beside a `?pair=` is dropped: a pairing link carries none.
    expect(peekSecret(TOKEN)).toBeNull();
    expect(takeBootDaemonLink()).toBeNull();
    // Any page can link here too: the pairing is only offered (ADR-230).
    expect(peekSecret(URI)).toBeNull();
    expect(takeBootPairing()).toBe(uri);
  });
});
