import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  installMemoryStorage,
  installStorageNamespace,
  memoryStorage,
  namespacedDatabaseName,
  storageNamespaceFor,
} from "./storageNamespace";

class MemoryStorage implements Storage {
  [name: string]: unknown;
  private readonly map = new Map<string, string>();
  get length(): number {
    return this.map.size;
  }
  key(index: number): string | null {
    return [...this.map.keys()][index] ?? null;
  }
  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string): void {
    this.map.set(key, value);
  }
  removeItem(key: string): void {
    this.map.delete(key);
  }
  clear(): void {
    this.map.clear();
  }
}

/** Node has no `StorageEvent`; this is the part of it the shim reads. */
class FakeStorageEvent extends Event {
  readonly key: string | null;
  readonly oldValue: string | null;
  readonly newValue: string | null;
  readonly url: string;
  readonly storageArea: Storage | null;
  constructor(type: string, init: StorageEventInit = {}) {
    super(type);
    this.key = init.key ?? null;
    this.oldValue = init.oldValue ?? null;
    this.newValue = init.newValue ?? null;
    this.url = init.url ?? "";
    this.storageArea = init.storageArea ?? null;
  }
}

beforeEach(() => {
  if (typeof StorageEvent === "undefined") vi.stubGlobal("StorageEvent", FakeStorageEvent);
});

class FakeChannel {
  constructor(readonly name: string) {}
}

function fakeIndexedDb() {
  return {
    open: vi.fn((name: string) => ({ name })),
    deleteDatabase: vi.fn((name: string) => ({ name })),
    cmp: vi.fn(() => 0),
    databases: vi.fn(async () => [
      { name: "rein-secrets", version: 1 },
      { name: "rein-secrets@/demo/", version: 1 },
      { name: "rein-secrets@/app/", version: 1 },
    ]),
  };
}

/** A window-shaped object over storage the test can inspect raw. */
function fakeWindow(local = new MemoryStorage(), session = new MemoryStorage()) {
  const target = new EventTarget() as EventTarget & Record<string, unknown>;
  target.localStorage = local;
  target.sessionStorage = session;
  target.indexedDB = fakeIndexedDb();
  target.BroadcastChannel = FakeChannel;
  return target as unknown as {
    localStorage: Storage;
    sessionStorage: Storage;
    indexedDB: IDBFactory & ReturnType<typeof fakeIndexedDb>;
    BroadcastChannel: typeof BroadcastChannel;
    addEventListener: EventTarget["addEventListener"];
    dispatchEvent: EventTarget["dispatchEvent"];
  };
}

describe("storageNamespaceFor", () => {
  it("is empty for the apps and vite dev, so their keys never move", () => {
    expect(storageNamespaceFor("/")).toBe("");
    expect(storageNamespaceFor(undefined)).toBe("");
    expect(storageNamespaceFor("./")).toBe("");
  });

  it("is the base for a sub-path build", () => {
    expect(storageNamespaceFor("/app/")).toBe("/app/");
    expect(storageNamespaceFor("/demo")).toBe("/demo/");
    expect(namespacedDatabaseName("rein-secrets", "/app/")).toBe("rein-secrets@/app/");
    expect(namespacedDatabaseName("rein-secrets", "")).toBe("rein-secrets");
  });
});

describe("installStorageNamespace", () => {
  it("installs nothing at the root base", () => {
    const local = new MemoryStorage();
    const win = fakeWindow(local);
    installStorageNamespace(win, "");
    win.localStorage.setItem("rein.theme", "dark");
    expect(local.getItem("rein.theme")).toBe("dark");
  });

  it("keeps the demo and the app out of each other's storage, both ways", () => {
    const local = new MemoryStorage();
    const session = new MemoryStorage();
    const app = fakeWindow(local, session);
    const demo = fakeWindow(local, session);
    installStorageNamespace(app, "/app/");
    installStorageNamespace(demo, "/demo/");

    app.localStorage.setItem("rein.theme", "dark");
    app.sessionStorage.setItem("rein.remote.pending-login", "real");
    demo.localStorage.setItem("rein.theme", "light");

    expect(app.localStorage.getItem("rein.theme")).toBe("dark");
    expect(demo.localStorage.getItem("rein.theme")).toBe("light");
    expect(demo.sessionStorage.getItem("rein.remote.pending-login")).toBeNull();

    // The demo's snapshot-and-clear (ADR-069) sees and clears only its own keys.
    expect(demo.localStorage.length).toBe(1);
    expect(demo.localStorage.key(0)).toBe("rein.theme");
    demo.localStorage.clear();
    demo.sessionStorage.clear();
    expect(app.localStorage.getItem("rein.theme")).toBe("dark");
    expect(app.sessionStorage.getItem("rein.remote.pending-login")).toBe("real");
    demo.localStorage.removeItem("rein.theme");
    expect(local.getItem("/app/rein.theme")).toBe("dark");
  });

  it("names IndexedDB databases per base and lists only its own", async () => {
    const win = fakeWindow();
    const inner = win.indexedDB;
    installStorageNamespace(win, "/app/");
    win.indexedDB.open("rein-secrets", 2);
    win.indexedDB.deleteDatabase("rein-thread-cache");
    expect(inner.open).toHaveBeenCalledWith("rein-secrets@/app/", 2);
    expect(inner.deleteDatabase).toHaveBeenCalledWith("rein-thread-cache@/app/");
    expect(await win.indexedDB.databases()).toEqual([{ name: "rein-secrets", version: 1 }]);
  });

  it("prefixes broadcast channels", () => {
    const win = fakeWindow();
    installStorageNamespace(win, "/demo/");
    const channel = new win.BroadcastChannel("rein") as unknown as FakeChannel;
    expect(channel.name).toBe("/demo/rein");
  });

  it("hands other tabs' writes to the app with its own key, and drops other builds'", () => {
    const local = new MemoryStorage();
    const win = fakeWindow(local);
    installStorageNamespace(win, "/app/");
    const seen: Array<string | null> = [];
    win.addEventListener("storage", (event) => seen.push((event as StorageEvent).key));

    const raw = (key: string | null) =>
      new StorageEvent("storage", { key, newValue: "1", storageArea: null });
    win.dispatchEvent(raw("/app/rein.drafts.thr_1"));
    win.dispatchEvent(raw("/demo/rein.drafts.thr_1"));
    win.dispatchEvent(raw("rein.theme"));
    win.dispatchEvent(raw(null));

    expect(seen).toEqual(["rein.drafts.thr_1", null]);
  });

  it("lies inside the one a build already has, for its demo", () => {
    const local = new MemoryStorage();
    const win = fakeWindow(local);
    installStorageNamespace(win, "/app/");
    installStorageNamespace(win, "rein-demo/");
    win.localStorage.setItem("rein.theme", "light");
    expect(local.getItem("/app/rein-demo/rein.theme")).toBe("light");
    const seen: Array<string | null> = [];
    win.addEventListener("storage", (event) => seen.push((event as StorageEvent).key));
    for (const key of ["/app/rein-demo/rein.theme", "/app/rein.theme", "rein-demo/rein.theme"]) {
      win.dispatchEvent(new StorageEvent("storage", { key, newValue: "1", storageArea: null }));
    }
    expect(seen).toEqual(["rein.theme"]);
  });

  it("is idempotent", () => {
    const local = new MemoryStorage();
    const win = fakeWindow(local);
    installStorageNamespace(win, "/app/");
    installStorageNamespace(win, "/app/");
    win.localStorage.setItem("k", "v");
    expect(local.getItem("/app/k")).toBe("v");
  });
});

/** A window on an opaque origin: every storage area throws, like a sandbox. */
function opaqueWindow() {
  const target = new EventTarget() as EventTarget & Record<string, unknown>;
  const refuse = () => {
    throw new DOMException("The document is sandboxed.", "SecurityError");
  };
  Object.defineProperty(target, "localStorage", { configurable: true, get: refuse });
  Object.defineProperty(target, "sessionStorage", { configurable: true, get: refuse });
  target.origin = "null";
  target.indexedDB = {
    open: vi.fn(() => refuse()),
  };
  target.BroadcastChannel = FakeChannel;
  return target as unknown as Window & { BroadcastChannel: typeof BroadcastChannel };
}

describe("installMemoryStorage", () => {
  it("gives an opaque origin memory-backed storage and no IndexedDB", () => {
    const target = opaqueWindow();
    expect(installMemoryStorage(target)).toBe(true);
    target.localStorage.setItem("rein.theme", "dark");
    target.sessionStorage.setItem("rein.pending", "1");
    expect(target.localStorage.getItem("rein.theme")).toBe("dark");
    expect(target.localStorage.length).toBe(1);
    expect(target.localStorage.key(0)).toBe("rein.theme");
    expect(target.sessionStorage.getItem("rein.theme")).toBeNull();
    target.localStorage.clear();
    expect(target.localStorage.getItem("rein.theme")).toBeNull();
    expect(target.indexedDB).toBeUndefined();
    expect(target.BroadcastChannel).not.toBe(FakeChannel);
  });

  it("keeps broadcast channels inside the document", async () => {
    const target = opaqueWindow();
    installMemoryStorage(target);
    const one = new target.BroadcastChannel("rein-sync");
    const two = new target.BroadcastChannel("rein-sync");
    const other = new target.BroadcastChannel("else");
    const heard: unknown[] = [];
    two.onmessage = (event: MessageEvent) => heard.push(event.data);
    other.onmessage = () => heard.push("wrong channel");
    one.onmessage = () => heard.push("echo");
    one.postMessage({ hello: 1 });
    await Promise.resolve();
    await Promise.resolve();
    expect(heard).toEqual([{ hello: 1 }]);
    two.close();
    one.postMessage("after close");
    await Promise.resolve();
    expect(heard).toEqual([{ hello: 1 }]);
  });

  it("leaves a normal origin alone, so the root and namespaced builds keep their stores", () => {
    const target = fakeWindow();
    const local = target.localStorage;
    const factory = target.indexedDB;
    (target as unknown as { origin: string }).origin = "https://rein.example.test";
    expect(installMemoryStorage(target)).toBe(false);
    expect(target.localStorage).toBe(local);
    expect(target.indexedDB).toBe(factory);
    expect(target.BroadcastChannel).toBe(FakeChannel);
  });

  it("replaces only a storage area that throws on a normal origin", () => {
    const target = fakeWindow();
    Object.defineProperty(target, "sessionStorage", {
      configurable: true,
      get: () => {
        throw new DOMException("blocked", "SecurityError");
      },
    });
    const local = target.localStorage;
    expect(installMemoryStorage(target)).toBe(false);
    expect(target.localStorage).toBe(local);
    target.sessionStorage.setItem("k", "v");
    expect(target.sessionStorage.getItem("k")).toBe("v");
  });

  it("is a full Storage", () => {
    const store = memoryStorage();
    store.setItem("a", "1");
    store.setItem("b", "2");
    store.removeItem("a");
    expect([store.length, store.key(0), store.getItem("b"), store.key(5)]).toEqual([
      1,
      "b",
      "2",
      null,
    ]);
  });
});

describe("boot order", () => {
  it("installs the namespace before any other module in main.tsx", async () => {
    const { readFile } = await import("node:fs/promises");
    const source = await readFile(new URL("../../main.tsx", import.meta.url), "utf8");
    const first = /^import\s+["'][^"']+["'];?$/m.exec(source)?.[0];
    expect(first).toBe('import "./lib/platform/storageBoot";');
    expect(source.indexOf("storageBoot")).toBeLessThan(source.search(/^import .* from /m));
  });

  it("keeps storageBoot free of imports that could read storage when they load", async () => {
    const { readFile } = await import("node:fs/promises");
    const boot = await readFile(new URL("./storageBoot.ts", import.meta.url), "utf8");
    const imports = [...boot.matchAll(/from\s+["']([^"']+)["']/g)].map((match) => match[1]);
    expect(imports).toEqual(["./storageNamespace"]);
    const namespace = await readFile(new URL("./storageNamespace.ts", import.meta.url), "utf8");
    expect(namespace).not.toMatch(/^import /m);
  });
});
