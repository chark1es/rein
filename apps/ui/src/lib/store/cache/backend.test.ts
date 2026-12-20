import { describe, expect, it } from "vitest";
import { indexedDbBackend } from "./backend";

/**
 * Just enough IndexedDB for the backend: one shared set of stores, and
 * connections the test can close the way a browser does (site data cleared,
 * a backgrounded WebView) or ask to step aside for another tab's upgrade.
 */
function fakeIndexedDb() {
  const stores = new Map<string, Map<string, unknown>>();
  const connections: FakeDb[] = [];
  let failOpens = 0;
  let failPuts = 0;

  class FakeDb {
    closed = false;
    onclose: (() => void) | null = null;
    onversionchange: (() => void) | null = null;
    objectStoreNames = { contains: (name: string) => stores.has(name) };
    createObjectStore(name: string) {
      stores.set(name, new Map());
    }
    close() {
      this.closed = true;
    }
    transaction(name: string) {
      if (this.closed) {
        throw Object.assign(new Error("The database connection is closing."), {
          name: "InvalidStateError",
        });
      }
      const rows = stores.get(name) ?? new Map<string, unknown>();
      const transaction = {
        oncomplete: null as null | (() => void),
        onerror: null,
        onabort: null,
        error: null,
        objectStore: () => ({
          get: (key: string) => answer(transaction, rows.get(key)),
          getAll: () => answer(transaction, [...rows.values()]),
          put: (row: { key: string }) => {
            if (failPuts > 0) {
              failPuts -= 1;
              return refuse(
                Object.assign(new Error("The quota has been exceeded."), {
                  name: "QuotaExceededError",
                }),
              );
            }
            rows.set(row.key, structuredClone(row));
            return answer(transaction, row.key);
          },
          delete: (key: string) => {
            rows.delete(key);
            return answer(transaction, undefined);
          },
        }),
      };
      return transaction;
    }
  }

  function answer(transaction: { oncomplete: null | (() => void) }, result: unknown) {
    const request = { result, onsuccess: null as null | (() => void), onerror: null };
    queueMicrotask(() => {
      request.onsuccess?.();
      transaction.oncomplete?.();
    });
    return request;
  }

  function refuse(error: Error) {
    const request = {
      result: undefined,
      error,
      onsuccess: null,
      onerror: null as null | (() => void),
    };
    queueMicrotask(() => request.onerror?.());
    return request;
  }

  const factory = {
    open: () => {
      const request = {
        result: undefined as unknown as FakeDb,
        error: null as Error | null,
        onupgradeneeded: null as null | (() => void),
        onsuccess: null as null | (() => void),
        onerror: null as null | (() => void),
        onblocked: null,
      };
      queueMicrotask(() => {
        if (failOpens > 0) {
          failOpens -= 1;
          request.error = new Error("open refused");
          request.onerror?.();
          return;
        }
        const db = new FakeDb();
        connections.push(db);
        request.result = db;
        if (stores.size === 0) request.onupgradeneeded?.();
        request.onsuccess?.();
      });
      return request;
    },
  };

  return {
    factory: factory as unknown as IDBFactory,
    connections,
    /** The browser closes a connection without being asked. */
    closeByBrowser(db: FakeDb) {
      db.closed = true;
    },
    failNextOpens(count: number) {
      failOpens = count;
    },
    failNextPuts(count: number) {
      failPuts = count;
    },
  };
}

describe("indexedDbBackend", () => {
  it("opens one shared connection", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    await Promise.all([
      backend?.put("logs", { key: "a" }),
      backend?.put("logs", { key: "b" }),
      backend?.get("logs", "a"),
    ]);
    expect(idb.connections).toHaveLength(1);
  });

  it("opens again after the browser closed the connection", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    await backend?.put("logs", { key: "a", text: "saved" });
    idb.closeByBrowser(idb.connections[0] as never);

    // Before the fix every call failed from here with InvalidStateError.
    expect(await backend?.get("logs", "a")).toEqual({ key: "a", text: "saved" });
    await backend?.put("logs", { key: "b" });
    expect(idb.connections).toHaveLength(2);
    expect(await backend?.getAll("logs")).toHaveLength(2);
  });

  it("drops a connection the browser reports closed, before the next call", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    await backend?.put("logs", { key: "a" });
    const first = idb.connections[0];
    if (!first) throw new Error("no connection");
    first.closed = true;
    first.onclose?.();
    await backend?.get("logs", "a");
    expect(idb.connections).toHaveLength(2);
  });

  it("steps aside for another tab's upgrade, and opens again afterwards", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    await backend?.put("logs", { key: "a" });
    const first = idb.connections[0];
    if (!first) throw new Error("no connection");
    first.onversionchange?.();
    expect(first.closed).toBe(true);
    expect(await backend?.get("logs", "a")).toEqual({ key: "a" });
    expect(idb.connections).toHaveLength(2);
  });

  it("carries on in memory when the closed connection cannot be reopened", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    await backend?.put("logs", { key: "a" });
    idb.closeByBrowser(idb.connections[0] as never);
    idb.failNextOpens(1);

    // The call that met the closed connection does not fail, and later ones
    // keep working for the rest of the page's life.
    await expect(backend?.put("logs", { key: "b", text: "kept" })).resolves.toBeUndefined();
    expect(await backend?.get("logs", "b")).toEqual({ key: "b", text: "kept" });
    // Nothing more is asked of the storage that failed.
    expect(idb.connections).toHaveLength(1);
  });

  it("reports a full quota on the retried write, and keeps using IndexedDB", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    await backend?.put("logs", { key: "a", text: "saved" });
    idb.closeByBrowser(idb.connections[0] as never);
    idb.failNextPuts(1);

    await expect(backend?.put("logs", { key: "b" })).rejects.toThrow("quota");
    // Not switched to memory: what IndexedDB holds is still read.
    expect(await backend?.get("logs", "a")).toEqual({ key: "a", text: "saved" });
    await backend?.put("logs", { key: "c" });
    expect(idb.connections).toHaveLength(2);
    expect(await backend?.getAll("logs")).toHaveLength(2);
  });

  it("still fails a call when the database never opened, so a later one may try again", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    idb.failNextOpens(1);
    await expect(backend?.get("logs", "a")).rejects.toThrow("open refused");
    await backend?.put("logs", { key: "a" });
    expect(await backend?.get("logs", "a")).toEqual({ key: "a" });
  });
});
