import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import {
  deleteSecret,
  getSecretStrict,
  onSecretNotSaved,
  onSecretSaved,
  peekSecret,
  prepareSecrets,
  readSecretFresh,
  resetSecretStoreForTests,
  SecretUnreadableError,
  setLegacyDatabaseTimeoutForTests,
  setSaveRetryForTests,
  setSecret,
  takeBootDaemonLink,
  takeBootPairing,
} from "./secrets";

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

function stubWindow(extra: Record<string, unknown> = {}): {
  local: Storage;
  session: Storage;
} {
  const local = memoryStorage();
  const session = memoryStorage();
  vi.stubGlobal("window", { localStorage: local, sessionStorage: session, ...extra });
  return { local, session };
}

beforeEach(() => {
  resetSecretStoreForTests();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("platform secret store", () => {
  it("never puts a secret in localStorage or sessionStorage", async () => {
    const { local, session } = stubWindow();
    await setSecret("rein.token", "super-secret-token");
    await expect(prepareSecrets()).resolves.toBeUndefined();
    expect(local.length).toBe(0);
    expect(session.length).toBe(0);
    expect(peekSecret("rein.token")).toBe("super-secret-token");
  });

  it("migrates legacy browser storage and deletes the copy", async () => {
    const local = memoryStorage();
    local.setItem("rein.token", "legacy-token");
    local.setItem("rein.secure.identity", "legacy-identity");
    local.setItem("rein.theme", "dark");
    const session = memoryStorage();
    session.setItem("rein.remote.credentials", "legacy-credentials");
    vi.stubGlobal("window", { localStorage: local, sessionStorage: session });

    await prepareSecrets();

    expect(peekSecret("rein.token")).toBe("legacy-token");
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-credentials");
    // Secret copies are gone; non-secret UI state is left alone.
    expect(local.getItem("rein.token")).toBeNull();
    expect(local.getItem("rein.secure.identity")).toBeNull();
    expect(local.getItem("rein.theme")).toBe("dark");
    expect(session.getItem("rein.remote.credentials")).toBeNull();
  });

  it("strips boot query secrets from a browser tab's address bar and stores none", async () => {
    const replaceState = vi.fn();
    const local = memoryStorage();
    const session = memoryStorage();
    vi.stubGlobal("window", {
      localStorage: local,
      sessionStorage: session,
      history: { replaceState },
      location: {
        href: "http://127.0.0.1:1420/t/abc?token=boot-token&pair=rein%3A%2F%2Fpair%3Fc%3D1&theme=dark",
      },
    });

    await prepareSecrets();

    // Anything can link to a browser tab: a `?token=` is never stored at
    // boot (ADR-230), and one beside a `?pair=` is dropped. A `?pair=` is
    // never stored either: it is handed over once, to be offered on Add a
    // computer (ADR-230).
    expect(peekSecret("rein.token")).toBeNull();
    expect(takeBootDaemonLink()).toBeNull();
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(takeBootPairing()).toBe("rein://pair?c=1");
    expect(takeBootPairing()).toBeNull();
    expect(replaceState).toHaveBeenCalledOnce();
    const [, , url] = replaceState.mock.calls[0] as [unknown, unknown, string];
    expect(url).not.toContain("token=");
    expect(url).not.toContain("pair=");
    expect(url).toContain("theme=dark");
    expect(local.length).toBe(0);
    expect(session.length).toBe(0);
  });

  it("hands a browser tab's `?daemon=` / `?token=` over once, every value, unstored", async () => {
    const replaceState = vi.fn();
    vi.stubGlobal("window", {
      localStorage: memoryStorage(),
      sessionStorage: memoryStorage(),
      history: { replaceState },
      location: {
        href: "http://127.0.0.1:1420/?daemon=ws%3A%2F%2Fa%2Fws&token=one&daemon=ws%3A%2F%2Fb%2Fws&theme=dark",
      },
    });

    await prepareSecrets();

    expect(peekSecret("rein.token")).toBeNull();
    expect(peekSecret("rein.pairing")).toBeNull();
    expect(takeBootDaemonLink()).toEqual({
      daemons: ["ws://a/ws", "ws://b/ws"],
      tokens: ["one"],
    });
    expect(takeBootDaemonLink()).toBeNull();
    const [, , url] = replaceState.mock.calls[0] as [unknown, unknown, string];
    expect(url).toBe("/?theme=dark");
  });

  it("keeps the desktop shell's own boot token and daemon (ADR-220)", async () => {
    const replaceState = vi.fn();
    vi.stubGlobal("window", {
      __TAURI_INTERNALS__: { invoke: async () => null },
      navigator: { userAgent: "Mozilla/5.0 (Macintosh)" },
      localStorage: memoryStorage(),
      sessionStorage: memoryStorage(),
      history: { replaceState },
      location: {
        href: "tauri://localhost/?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=boot-token&wsl_primary=Ubuntu",
      },
    });

    await prepareSecrets();

    expect(peekSecret("rein.token")).toBe("boot-token");
    expect(takeBootDaemonLink()).toBeNull();
    const [, , url] = replaceState.mock.calls[0] as [unknown, unknown, string];
    expect(url).toBe("/?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&wsl_primary=Ubuntu");
  });
});

/**
 * A desktop shell whose OS keychain is a map keyed `service/account`.
 * `refuseDeletes` lists entries whose delete fails (for example a denied ACL
 * prompt after the app's signature changed).
 */
function stubDesktopKeychain(
  entries: Record<string, string>,
  refuseWrites = false,
  refuseDeletes = new Set<string>(),
) {
  const keychain = new Map(Object.entries(entries));
  const invoke = async (command: string, args: Record<string, string>) => {
    const id = `${args.service}/${args.account}`;
    if (command === "keychain_get") return keychain.get(id) ?? null;
    if (command === "keychain_set") {
      if (refuseWrites) throw new Error("locked");
      keychain.set(id, args.secret ?? "");
      return null;
    }
    if (command === "keychain_delete") {
      if (refuseDeletes.has(id)) throw new Error("denied");
      keychain.delete(id);
      return null;
    }
    throw new Error(`unexpected ${command}`);
  };
  stubWindow({
    __TAURI_INTERNALS__: { invoke },
    navigator: { userAgent: "Mozilla/5.0 (Macintosh)" },
    location: { href: "tauri://localhost/" },
    history: { replaceState: () => undefined },
  });
  return keychain;
}

describe("secrets h4rn 1.x stored", () => {
  it("moves a 1.x keychain entry to the rein name", async () => {
    const keychain = stubDesktopKeychain({
      "h4rn/h4rn.remote.credentials": "legacy-credentials",
      "h4rn/h4rn.token": "legacy-token",
    });
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-credentials");
    expect(peekSecret("rein.token")).toBe("legacy-token");
    expect(keychain.get("rein/rein.token")).toBe("legacy-token");
    expect(keychain.has("h4rn/h4rn.token")).toBe(false);
  });

  it("keeps the 1.x entry when the new write fails", async () => {
    const keychain = stubDesktopKeychain({ "h4rn/h4rn.token": "legacy-token" }, true);
    await prepareSecrets();
    expect(peekSecret("rein.token")).toBe("legacy-token");
    expect(keychain.get("h4rn/h4rn.token")).toBe("legacy-token");
  });

  it("prefers the rein entry and deletes both on sign-out", async () => {
    const keychain = stubDesktopKeychain({
      "rein/rein.token": "current",
      "h4rn/h4rn.token": "stale",
    });
    await prepareSecrets();
    expect(peekSecret("rein.token")).toBe("current");
    await deleteSecret("rein.token");
    expect(keychain.has("rein/rein.token")).toBe(false);
    expect(keychain.has("h4rn/h4rn.token")).toBe(false);
  });

  it("moves the pre-ADR-038 h4rn-connect entry", async () => {
    const keychain = stubDesktopKeychain({ "h4rn-connect/credentials": "oldest" });
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("oldest");
    expect(keychain.has("h4rn-connect/credentials")).toBe(false);
  });

  it("a sign-out removes the pre-ADR-038 entry the start could not delete", async () => {
    const refuseDeletes = new Set(["h4rn-connect/credentials"]);
    const keychain = stubDesktopKeychain(
      { "h4rn-connect/credentials": "oldest" },
      false,
      refuseDeletes,
    );
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("oldest");
    // The start copied it over but the keychain refused the delete.
    expect(keychain.get("h4rn-connect/credentials")).toBe("oldest");

    refuseDeletes.clear();
    await deleteSecret("rein.remote.credentials");
    expect(keychain.has("h4rn-connect/credentials")).toBe(false);

    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
  });
});

/** Stores `entries` the way 1.x did: AES-GCM records in `h4rn-secrets`. */
async function seedLegacyWebStore(
  idb: FakeIndexedDb,
  entries: Record<string, string>,
  options: { corrupt?: string[]; withoutKey?: boolean } = {},
): Promise<void> {
  const key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, [
    "encrypt",
    "decrypt",
  ]);
  const records = new Map<unknown, Record<string, unknown>>();
  for (const [name, value] of Object.entries(entries)) {
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const data = options.corrupt?.includes(name)
      ? new Uint8Array(32).buffer
      : await crypto.subtle.encrypt(
          { name: "AES-GCM", iv, additionalData: new TextEncoder().encode(name) },
          key,
          new TextEncoder().encode(value),
        );
    records.set(name, { key: name, iv, data });
  }
  const meta = new Map<unknown, Record<string, unknown>>();
  if (!options.withoutKey) meta.set("wrap", { id: "wrap", key });
  idb.databases.set("h4rn-secrets", {
    stores: new Map([
      ["records", { keyPath: "key", rows: records }],
      ["meta", { keyPath: "id", rows: meta }],
    ]),
  });
}

describe("browser secrets h4rn 1.x stored", () => {
  let idb: FakeIndexedDb;

  beforeEach(() => {
    idb = fakeIndexedDb();
    vi.stubGlobal("indexedDB", idb.factory);
    stubWindow();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  const legacyRecords = () => [...(idb.rows("h4rn-secrets", "records")?.keys() ?? [])].sort();

  it("moves every record to rein-secrets and then deletes it from h4rn-secrets", async () => {
    await seedLegacyWebStore(idb, {
      "h4rn.secure.identity": "legacy-identity",
      "h4rn.remote.credentials": "legacy-refresh",
    });
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-refresh");
    expect([...(idb.rows("rein-secrets", "records")?.keys() ?? [])].sort()).toEqual([
      "rein.remote.credentials",
      "rein.secure.identity",
    ]);
    // Record by record: the emptied database stays, and nothing deletes it
    // (that would wait for every open 1.3 tab).
    expect(legacyRecords()).toEqual([]);
    expect(idb.deleteCalls()).toBe(0);
    expect(idb.openConnections("h4rn-secrets")).toBe(0);

    // The copies are durable: a fresh page load reads them back.
    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
  });

  it("keeps h4rn-secrets when the rein wrapping key cannot be created", async () => {
    await seedLegacyWebStore(idb, { "h4rn.secure.identity": "legacy-identity" });
    vi.spyOn(crypto.subtle, "generateKey").mockRejectedValue(new Error("denied"));
    await prepareSecrets();
    // This page load still works from memory, and the only durable copy stays.
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(legacyRecords()).toEqual(["h4rn.secure.identity"]);
  });

  it("keeps a record that cannot be decrypted and moves the rest", async () => {
    await seedLegacyWebStore(
      idb,
      { "h4rn.secure.identity": "legacy-identity", "h4rn.remote.credentials": "unreadable" },
      { corrupt: ["h4rn.remote.credentials"] },
    );
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    expect(idb.rows("rein-secrets", "records")?.has("rein.secure.identity")).toBe(true);
    expect(legacyRecords()).toEqual(["h4rn.remote.credentials"]);
  });

  it("keeps h4rn-secrets when its records cannot be read without a key", async () => {
    await seedLegacyWebStore(
      idb,
      { "h4rn.secure.identity": "legacy-identity" },
      { withoutKey: true },
    );
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBeNull();
    expect(legacyRecords()).toEqual(["h4rn.secure.identity"]);
  });

  it("keeps h4rn-secrets when a rein write fails", async () => {
    await seedLegacyWebStore(idb, { "h4rn.secure.identity": "legacy-identity" });
    idb.failWrites("rein-secrets", "records");
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(idb.rows("rein-secrets", "records")?.size ?? 0).toBe(0);
    expect(legacyRecords()).toEqual(["h4rn.secure.identity"]);
  });

  it("finishes the move on a later start once writes succeed", async () => {
    await seedLegacyWebStore(idb, { "h4rn.secure.identity": "legacy-identity" });
    vi.spyOn(crypto.subtle, "generateKey").mockRejectedValueOnce(new Error("denied"));
    await prepareSecrets();
    expect(legacyRecords()).toEqual(["h4rn.secure.identity"]);

    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(idb.rows("rein-secrets", "records")?.has("rein.secure.identity")).toBe(true);
    expect(legacyRecords()).toEqual([]);
  });

  it("a sign-out after a failed move stays signed out on reload", async () => {
    await seedLegacyWebStore(idb, {
      "h4rn.remote.credentials": "legacy-refresh",
      "h4rn.secure.identity": "legacy-identity",
    });
    // The first start cannot store anything in rein-secrets, so h4rn-secrets stays.
    vi.spyOn(crypto.subtle, "generateKey").mockRejectedValueOnce(new Error("denied"));
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-refresh");
    expect(legacyRecords()).toEqual(["h4rn.remote.credentials", "h4rn.secure.identity"]);

    await deleteSecret("rein.remote.credentials");
    expect(legacyRecords()).toEqual(["h4rn.secure.identity"]);
    // The delete committed, so no tombstone is left.
    expect(window.localStorage.getItem("rein.secrets.cleared-legacy")).toBeNull();

    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    // Other secrets still carry over.
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(legacyRecords()).toEqual([]);
  });

  it("a sign-out the legacy store refuses is remembered until a later start deletes it", async () => {
    await seedLegacyWebStore(idb, {
      "h4rn.remote.credentials": "legacy-refresh",
      "h4rn.secure.identity": "legacy-identity",
    });
    vi.spyOn(crypto.subtle, "generateKey").mockRejectedValueOnce(new Error("denied"));
    await prepareSecrets();
    idb.failWrites("h4rn-secrets", "records");

    await deleteSecret("rein.remote.credentials");
    // The record could not be deleted, so its name is remembered instead.
    expect(legacyRecords()).toContain("h4rn.remote.credentials");
    const tombstones = () => window.localStorage.getItem("rein.secrets.cleared-legacy");
    expect(tombstones()).toBe(JSON.stringify(["h4rn.remote.credentials"]));

    // h4rn-secrets still refuses deletes: the tombstone stays and is honoured.
    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(idb.rows("rein-secrets", "records")?.has("rein.remote.credentials")).toBe(false);
    expect(legacyRecords()).toContain("h4rn.remote.credentials");
    expect(tombstones()).toBe(JSON.stringify(["h4rn.remote.credentials"]));

    // Once the delete goes through, the record and the tombstone are gone.
    idb.allowWrites("h4rn-secrets", "records");
    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    expect(legacyRecords()).toEqual([]);
    expect(tombstones()).toBeNull();
  });

  it("an open 1.3 tab does not hold up the move or a sign-out", async () => {
    await seedLegacyWebStore(idb, {
      "h4rn.remote.credentials": "legacy-refresh",
      "h4rn.secure.identity": "legacy-identity",
    });
    // The 1.3 tab keeps its connection and ignores versionchange.
    const release = idb.holdConnection("h4rn-secrets");
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-refresh");
    expect(legacyRecords()).toEqual([]);
    expect(idb.deleteCalls()).toBe(0);

    await deleteSecret("rein.remote.credentials");
    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    release();
  });

  it("a blocked delete of h4rn-secrets cannot stall start or sign-out", async () => {
    setLegacyDatabaseTimeoutForTests(50);
    await seedLegacyWebStore(idb, { "h4rn.secure.identity": "legacy-identity" });
    await prepareSecrets();
    await setSecret("rein.remote.credentials", "current-refresh");
    expect(legacyRecords()).toEqual([]);
    // A record a 1.3 tab wrote afterwards, then a whole-database delete (from
    // an earlier build, or another tab) that the 1.3 tab's connection blocks.
    await seedLegacyWebStore(idb, { "h4rn.remote.credentials": "stale-refresh" });
    const release = idb.holdConnection("h4rn-secrets");
    let blocked = false;
    const deletion = indexedDB.deleteDatabase("h4rn-secrets");
    deletion.onblocked = () => {
      blocked = true;
    };
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(blocked).toBe(true);

    // Every open of h4rn-secrets now waits behind the delete: start finishes anyway.
    resetSecretStoreForTests();
    setLegacyDatabaseTimeoutForTests(50);
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBe("legacy-identity");
    expect(peekSecret("rein.remote.credentials")).toBe("current-refresh");

    // So does a sign-out, which leaves a tombstone for the record it could not reach.
    await deleteSecret("rein.remote.credentials");
    const tombstones = () => window.localStorage.getItem("rein.secrets.cleared-legacy");
    expect(tombstones()).toBe(JSON.stringify(["h4rn.remote.credentials"]));

    // When the 1.3 tab closes, the delete finishes; the opens that gave up
    // close the connections they get late.
    release();
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(idb.openConnections("h4rn-secrets")).toBe(0);
  });

  it("a blocked open with a record still in h4rn-secrets keeps the sign-out", async () => {
    setLegacyDatabaseTimeoutForTests(50);
    await seedLegacyWebStore(idb, { "h4rn.remote.credentials": "legacy-refresh" });
    const release = idb.holdConnection("h4rn-secrets");
    indexedDB.deleteDatabase("h4rn-secrets");
    // The first start cannot open h4rn-secrets at all, and does not wait for it.
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    await setSecret("rein.remote.credentials", "fresh");
    await deleteSecret("rein.remote.credentials");
    expect(window.localStorage.getItem("rein.secrets.cleared-legacy")).toBe(
      JSON.stringify(["h4rn.remote.credentials"]),
    );
    release();
    await new Promise((resolve) => setTimeout(resolve, 10));
  });

  /** Holds the next AES-GCM encryption until the returned release is called. */
  function holdNextEncryption(): () => void {
    const encrypt = crypto.subtle.encrypt.bind(crypto.subtle);
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.spyOn(crypto.subtle, "encrypt").mockImplementationOnce(
      async (...args: Parameters<SubtleCrypto["encrypt"]>) => {
        await gate;
        return encrypt(...args);
      },
    );
    return release;
  }

  const reinRecords = () => [...(idb.rows("rein-secrets", "records")?.keys() ?? [])].sort();
  const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

  it("a move still writing when the person signs out cannot bring the session back", async () => {
    setLegacyDatabaseTimeoutForTests(50);
    await seedLegacyWebStore(idb, { "h4rn.remote.credentials": "legacy-refresh" });
    // Slow storage: the copy is still being prepared when start stops waiting.
    const release = holdNextEncryption();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-refresh");

    await deleteSecret("rein.remote.credentials");
    // The copy finishes after the sign-out; it must not land.
    release();
    await settle();
    expect(reinRecords()).toEqual([]);

    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
  });

  it("a move that finishes after start-up waits for the next start, and a sign-out still holds", async () => {
    setLegacyDatabaseTimeoutForTests(50);
    await seedLegacyWebStore(idb, { "h4rn.remote.credentials": "legacy-refresh" });
    const release = holdNextEncryption();
    await prepareSecrets();
    // The copy finishes after start stopped waiting, before any sign-out.
    release();
    await settle();
    // It was abandoned at the deadline, so the 1.x record stays for the next start.
    expect(reinRecords()).toEqual([]);
    expect(legacyRecords()).toEqual(["h4rn.remote.credentials"]);
    expect(peekSecret("rein.remote.credentials")).toBe("legacy-refresh");

    await deleteSecret("rein.remote.credentials");
    await settle();
    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
    expect(reinRecords()).toEqual([]);
    expect(legacyRecords()).toEqual([]);
  });

  it("a move that finishes in time carries over and later reloads keep it", async () => {
    await seedLegacyWebStore(idb, { "h4rn.remote.credentials": "legacy-refresh" });
    const release = holdNextEncryption();
    const started = prepareSecrets();
    await new Promise((resolve) => setTimeout(resolve, 5));
    release();
    await started;
    expect(reinRecords()).toEqual(["rein.remote.credentials"]);
    expect(legacyRecords()).toEqual([]);
  });

  it("a sign-out right after a write is never undone by that write", async () => {
    await prepareSecrets();
    const release = holdNextEncryption();
    const write = setSecret("rein.remote.credentials", "fresh-refresh");
    await new Promise((resolve) => setTimeout(resolve, 0));
    await deleteSecret("rein.remote.credentials");
    release();
    await write;
    await settle();
    expect(reinRecords()).toEqual([]);

    resetSecretStoreForTests();
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBeNull();
  });

  it("clearing a secret also drops 1.x Web Storage copies", async () => {
    await prepareSecrets();
    window.localStorage.setItem("h4rn.remote.credentials", "stale");
    window.sessionStorage.setItem("rein.remote.credentials", "stale");
    await deleteSecret("rein.remote.credentials");
    expect(window.localStorage.getItem("h4rn.remote.credentials")).toBeNull();
    expect(window.sessionStorage.getItem("rein.remote.credentials")).toBeNull();
  });
});

describe("a native store that fails to answer (ADR-100)", () => {
  /** A phone whose keystore fails reads of `failing` until told otherwise. */
  function stubPhone(entries: Record<string, string>, failing: Set<string>) {
    const store = new Map(Object.entries(entries));
    const writes: string[] = [];
    const invoke = async (command: string, args: Record<string, string>) => {
      if (command === "secret_get") {
        if (failing.has(args.key ?? "")) throw new Error("Keystore operation failed");
        return store.get(args.key ?? "") ?? null;
      }
      if (command === "secret_set") {
        writes.push(args.key ?? "");
        store.set(args.key ?? "", args.value ?? "");
        return null;
      }
      if (command === "secret_delete") {
        store.delete(args.key ?? "");
        return null;
      }
      throw new Error(`unexpected ${command}`);
    };
    stubWindow({
      __TAURI_INTERNALS__: { invoke },
      navigator: { userAgent: "Mozilla/5.0 (Linux; Android 15; Pixel 9)" },
      location: { href: "http://tauri.localhost/" },
      history: { replaceState: () => undefined },
    });
    vi.stubGlobal("navigator", { userAgent: "Mozilla/5.0 (Linux; Android 15; Pixel 9)" });
    return { store, writes };
  }

  afterEach(() => {
    vi.useRealTimers();
  });

  it("says a key it could not read is unreadable, not missing, and reads it once it can", async () => {
    const failing = new Set(["rein.secure.identity"]);
    const { writes } = stubPhone({ "rein.secure.identity": "the-device-key" }, failing);
    await prepareSecrets();
    // Boot's synchronous view has nothing, as before...
    expect(peekSecret("rein.secure.identity")).toBeNull();
    // ...but a strict read does not answer "none", which would make a new
    // device key and a new device on rein-connect.
    vi.useFakeTimers();
    const read = getSecretStrict("rein.secure.identity").catch((error: unknown) => error);
    await vi.runAllTimersAsync();
    expect(await read).toBeInstanceOf(SecretUnreadableError);
    expect(writes).toEqual([]);

    failing.clear();
    const again = getSecretStrict("rein.secure.identity");
    await vi.runAllTimersAsync();
    await expect(again).resolves.toBe("the-device-key");
  });

  it("reads what a cold start finds in the keystore: the shell answers the bare value", async () => {
    // `secret_get` is `Option<String>` in Rust, so the answer is the string
    // itself. Reading `.value` off it made every saved session and device
    // key read as missing, and the phone signed in again as a new device.
    stubPhone(
      { "rein.remote.credentials": "saved-session", "rein.secure.identity": "the-device-key" },
      new Set(),
    );
    await prepareSecrets();
    expect(peekSecret("rein.remote.credentials")).toBe("saved-session");
    await expect(getSecretStrict("rein.secure.identity")).resolves.toBe("the-device-key");
  });

  it("treats an answer it doesn't understand as unreadable, not missing", async () => {
    const invoke = async (command: string) => {
      if (command === "secret_get") return { unexpected: true };
      throw new Error(`unexpected ${command}`);
    };
    stubWindow({
      __TAURI_INTERNALS__: { invoke },
      navigator: { userAgent: "Mozilla/5.0 (Linux; Android 15; Pixel 9)" },
      location: { href: "http://tauri.localhost/" },
      history: { replaceState: () => undefined },
    });
    vi.stubGlobal("navigator", { userAgent: "Mozilla/5.0 (Linux; Android 15; Pixel 9)" });
    vi.useFakeTimers();
    const read = getSecretStrict("rein.secure.identity").catch((error: unknown) => error);
    await vi.runAllTimersAsync();
    expect(await read).toBeInstanceOf(SecretUnreadableError);
  });

  it("answers none for a key that was never stored", async () => {
    stubPhone({}, new Set());
    await expect(getSecretStrict("rein.secure.identity")).resolves.toBeNull();
  });

  it("rides out a store that answers on a retry", async () => {
    const failing = new Set(["rein.remote.credentials"]);
    stubPhone({ "rein.remote.credentials": "saved-session" }, failing);
    await prepareSecrets();
    vi.useFakeTimers();
    const read = getSecretStrict("rein.remote.credentials");
    // The keystore comes up while the read waits to try again.
    failing.clear();
    await vi.runAllTimersAsync();
    await expect(read).resolves.toBe("saved-session");
  });
});

describe("the browser's secret database when it can't be opened (ADR-100)", () => {
  /** IndexedDB whose opens fail while `failing.on` is set. */
  function flakyIndexedDb(idb: FakeIndexedDb, failing: { on: boolean }): IDBFactory {
    const real = idb.factory;
    return new Proxy(real, {
      get(target, property, receiver) {
        if (property !== "open") return Reflect.get(target, property, receiver);
        return (name: string, version?: number) => {
          if (!failing.on) return target.open(name, version);
          const request = {
            onsuccess: null,
            onerror: null as (() => void) | null,
            onblocked: null,
            onupgradeneeded: null,
            result: undefined,
            error: new DOMException("The operation failed", "UnknownError"),
          };
          setTimeout(() => request.onerror?.(), 0);
          return request as unknown as IDBOpenDBRequest;
        };
      },
    });
  }

  afterEach(() => {
    vi.useRealTimers();
  });

  it("never reads a key as missing while the database is out of reach", async () => {
    const idb = fakeIndexedDb();
    const failing = { on: false };
    vi.stubGlobal("indexedDB", flakyIndexedDb(idb, failing));
    stubWindow();
    await setSecret("rein.secure.identity", "the-device-key");

    // A new page load whose database open fails.
    resetSecretStoreForTests();
    failing.on = true;
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBeNull();
    vi.useFakeTimers();
    const read = getSecretStrict("rein.secure.identity").catch((error: unknown) => error);
    await vi.runAllTimersAsync();
    // Not "none": that would make a new device key and a new device.
    expect(await read).toBeInstanceOf(SecretUnreadableError);

    // Once it opens, the key is there as it was.
    failing.on = false;
    const again = getSecretStrict("rein.secure.identity");
    await vi.runAllTimersAsync();
    await expect(again).resolves.toBe("the-device-key");
  });

  it("answers none for a key a readable database doesn't hold", async () => {
    const idb = fakeIndexedDb();
    vi.stubGlobal("indexedDB", idb.factory);
    stubWindow();
    await expect(getSecretStrict("rein.secure.identity")).resolves.toBeNull();
  });

  it("keeps the memory-only store where there is no IndexedDB at all", async () => {
    stubWindow();
    await expect(getSecretStrict("rein.secure.identity")).resolves.toBeNull();
  });
});

describe("a write the store refuses (ADR-100)", () => {
  it("is tried again, and said out loud when every try fails", async () => {
    const keychain = stubDesktopKeychain({}, true);
    setSaveRetryForTests([0, 0]);
    const notSaved: string[] = [];
    onSecretNotSaved((key) => notSaved.push(key));

    await setSecret("rein.remote.credentials", "rotated-session");
    await vi.waitFor(() => expect(notSaved).toEqual(["rein.remote.credentials"]));
    expect(keychain.has("rein/rein.remote.credentials")).toBe(false);
  });

  it("lands on a later try when the store comes back", async () => {
    const refuse = { on: true };
    const keychain = new Map<string, string>();
    stubWindow({
      __TAURI_INTERNALS__: {
        invoke: async (command: string, args: Record<string, string>) => {
          const id = `${args.service}/${args.account}`;
          if (command === "keychain_get") return keychain.get(id) ?? null;
          if (command === "keychain_set") {
            if (refuse.on) {
              refuse.on = false;
              throw new Error("the keychain is locked");
            }
            keychain.set(id, args.secret ?? "");
            return null;
          }
          return null;
        },
      },
      navigator: { userAgent: "Mozilla/5.0 (Windows NT 10.0)" },
      location: { href: "tauri://localhost/" },
      history: { replaceState: () => undefined },
    });
    setSaveRetryForTests([0, 0]);
    const notSaved: string[] = [];
    onSecretNotSaved((key) => notSaved.push(key));

    await setSecret("rein.remote.credentials", "rotated-session");
    await vi.waitFor(() =>
      expect(keychain.get("rein/rein.remote.credentials")).toBe("rotated-session"),
    );
    expect(notSaved).toEqual([]);
  });

  it("is not retried over a newer write", async () => {
    const keychain = stubDesktopKeychain({}, true);
    setSaveRetryForTests([0, 0]);
    const notSaved: string[] = [];
    onSecretNotSaved((key) => notSaved.push(key));
    await setSecret("rein.remote.credentials", "first");
    await deleteSecret("rein.remote.credentials");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(notSaved).toEqual([]);
    expect(keychain.size).toBe(0);
  });
});

describe("the browser store's wrapping key when it can't be read (ADR-100)", () => {
  /** IndexedDB whose `meta` store throws while `failing.on` is set. */
  function flakyMeta(idb: FakeIndexedDb, failing: { on: boolean }): IDBFactory {
    const wrapDatabase = (database: IDBDatabase) =>
      new Proxy(database, {
        get(target, property, receiver) {
          if (property !== "transaction") {
            const value = Reflect.get(target, property, receiver);
            return typeof value === "function" ? value.bind(target) : value;
          }
          return (stores: string | string[], mode?: IDBTransactionMode) => {
            const names = Array.isArray(stores) ? stores : [stores];
            if (failing.on && names.includes("meta")) {
              throw new DOMException("The database is busy", "InvalidStateError");
            }
            return target.transaction(stores, mode);
          };
        },
      });
    return new Proxy(idb.factory, {
      get(target, property, receiver) {
        if (property !== "open") return Reflect.get(target, property, receiver);
        return (name: string, version?: number) => {
          const request = target.open(name, version);
          return new Proxy(request, {
            get(inner, key) {
              const value = Reflect.get(inner, key);
              return key === "result" && value ? wrapDatabase(value as IDBDatabase) : value;
            },
            set(inner, key, value) {
              return Reflect.set(inner, key, value);
            },
          });
        };
      },
    });
  }

  afterEach(() => {
    vi.useRealTimers();
  });

  it("is asked for again, so a strict read recovers without a reload", async () => {
    const idb = fakeIndexedDb();
    const failing = { on: false };
    vi.stubGlobal("indexedDB", flakyMeta(idb, failing));
    stubWindow();
    await setSecret("rein.secure.identity", "the-device-key");

    // A new page load whose wrapping-key read fails.
    resetSecretStoreForTests();
    failing.on = true;
    await prepareSecrets();
    expect(peekSecret("rein.secure.identity")).toBeNull();
    vi.useFakeTimers();
    const read = getSecretStrict("rein.secure.identity").catch((error: unknown) => error);
    await vi.runAllTimersAsync();
    expect(await read).toBeInstanceOf(SecretUnreadableError);

    // The key is readable again: the same page reads the secret, and the
    // records were never sealed under a new key.
    failing.on = false;
    const again = getSecretStrict("rein.secure.identity");
    await vi.runAllTimersAsync();
    await expect(again).resolves.toBe("the-device-key");
  });
});

describe("a connection to the secret database that was closed", () => {
  const KEY = "rein.remote.credentials";
  let idb: FakeIndexedDb;

  beforeEach(async () => {
    idb = fakeIndexedDb();
    vi.stubGlobal("indexedDB", idb.factory);
    stubWindow();
    // A refused save is not tried again within these tests, so what lands
    // landed on the first try.
    setSaveRetryForTests([]);
    await setSecret(KEY, "first");
  });

  /** What a new page load finds stored. */
  async function afterRestart(): Promise<string | null> {
    resetSecretStoreForTests();
    await prepareSecrets();
    return peekSecret(KEY);
  }

  it.each([
    ["says so", true],
    ["says nothing", false],
  ])("still saves a renewed sign-in when the browser %s", async (_name, say) => {
    const notSaved: string[] = [];
    onSecretNotSaved((key) => notSaved.push(key));
    idb.closeByBrowser("rein-secrets", say);

    await setSecret(KEY, "renewed");
    expect(notSaved).toEqual([]);
    expect(await afterRestart()).toBe("renewed");
  });

  it("is opened again once for calls made together", async () => {
    idb.closeByBrowser("rein-secrets", false);
    await Promise.all([setSecret(KEY, "renewed"), setSecret("rein.secure.pin", "pin")]);
    expect(idb.openConnections("rein-secrets")).toBe(1);
    expect(await afterRestart()).toBe("renewed");
    expect(peekSecret("rein.secure.pin")).toBe("pin");
  });

  it("makes way for another tab's upgrade and is opened again afterwards", async () => {
    idb.versionChange("rein-secrets");
    expect(idb.openConnections("rein-secrets")).toBe(0);
    await setSecret(KEY, "renewed");
    expect(await afterRestart()).toBe("renewed");
  });

  it("still signs out, and no save from before it comes back", async () => {
    idb.closeByBrowser("rein-secrets", false);
    const late = setSecret(KEY, "renewed");
    await deleteSecret(KEY);
    await late;
    expect(await afterRestart()).toBeNull();
  });

  it("signs out on a later try when the store refuses the first", async () => {
    setSaveRetryForTests([0, 0]);
    idb.failWrites("rein-secrets", "records");
    await deleteSecret(KEY);
    idb.allowWrites("rein-secrets", "records");
    await vi.waitFor(() => expect(idb.rows("rein-secrets", "records")?.size).toBe(0));
  });

  /** The same browser in another tab: its own copy of the module over the same stores. */
  async function openTab() {
    vi.resetModules();
    return import("./secrets");
  }

  it("leaves a sign-in made in another tab alone when a sign-out is tried again", async () => {
    const other = await openTab();
    await other.prepareSecrets();
    setSaveRetryForTests([80]);
    idb.failWrites("rein-secrets", "records");
    await deleteSecret(KEY);
    idb.allowWrites("rein-secrets", "records");
    await other.setSecret(KEY, "signed in again");
    await new Promise((resolve) => setTimeout(resolve, 160));
    expect(await afterRestart()).toBe("signed in again");
  });

  it("leaves a sign-out made in another tab alone when a save is tried again", async () => {
    const other = await openTab();
    await other.prepareSecrets();
    setSaveRetryForTests([80]);
    idb.failWrites("rein-secrets", "records");
    await setSecret(KEY, "renewed");
    idb.allowWrites("rein-secrets", "records");
    await other.deleteSecret(KEY);
    await new Promise((resolve) => setTimeout(resolve, 160));
    expect(await afterRestart()).toBeNull();
  });

  it("signs in again after a sign-out, also when localStorage was emptied", async () => {
    for (let round = 0; round < 3; round += 1) await deleteSecret(KEY);
    window.localStorage.clear();
    const other = await openTab();
    await other.setSecret(KEY, "back");
    expect(await afterRestart()).toBe("back");
  });

  it("keeps the sign-in of an open page when the browser emptied the store", async () => {
    idb.databases.delete("rein-secrets");
    idb.closeByBrowser("rein-secrets", true);
    expect(await readSecretFresh(KEY)).toBe("first");
    // Sealed under the new store's own key, so the next start can read it.
    await setSecret(KEY, "renewed");
    expect(await afterRestart()).toBe("renewed");
  });

  it("is not opened again for a write the quota refused", async () => {
    const notSaved: string[] = [];
    onSecretNotSaved((key) => notSaved.push(key));
    const open = vi.spyOn(idb.factory, "open");
    idb.failWrites("rein-secrets", "records");
    await setSecret(KEY, "renewed");
    await vi.waitFor(() => expect(notSaved).toEqual([KEY]));
    expect(open).not.toHaveBeenCalled();
  });
});

describe("a secret reported not saved", () => {
  it("is reported saved once a later write lands", async () => {
    const refuse = { on: true };
    const keychain = new Map<string, string>();
    stubWindow({
      __TAURI_INTERNALS__: {
        invoke: async (command: string, args: Record<string, string>) => {
          const id = `${args.service}/${args.account}`;
          if (command === "keychain_get") return keychain.get(id) ?? null;
          if (command === "keychain_set") {
            if (refuse.on) throw new Error("the keychain is locked");
            keychain.set(id, args.secret ?? "");
          }
          return null;
        },
      },
      navigator: { userAgent: "Mozilla/5.0 (Windows NT 10.0)" },
      location: { href: "tauri://localhost/" },
      history: { replaceState: () => undefined },
    });
    setSaveRetryForTests([0]);
    const events: string[] = [];
    onSecretNotSaved((key) => events.push(`not saved ${key}`));
    onSecretSaved((key) => events.push(`saved ${key}`));

    await setSecret("rein.remote.credentials", "first");
    await vi.waitFor(() => expect(events).toEqual(["not saved rein.remote.credentials"]));
    refuse.on = false;
    await setSecret("rein.remote.credentials", "second");
    expect(events).toEqual(["not saved rein.remote.credentials", "saved rein.remote.credentials"]);
  });
});
