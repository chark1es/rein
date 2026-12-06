/**
 * Where saved threads live (ADR-094).
 *
 * The thread cache talks to this small key-value surface instead of
 * IndexedDB directly, so its limits and eviction are tested against an
 * in-memory store and the browser store stays a thin adapter. Every store is
 * keyed by a `key` field on the row.
 */

/** The cache's stores: one index row and one list per host, one row per saved log. */
export type CacheStoreName = "hosts" | "lists" | "logs" | "targets";

const STORES: readonly CacheStoreName[] = ["hosts", "lists", "logs", "targets"];

/** A row in any cache store. */
export type CacheRow = { key: string };

export interface CacheBackend {
  get<T extends CacheRow>(store: CacheStoreName, key: string): Promise<T | undefined>;
  getAll<T extends CacheRow>(store: CacheStoreName): Promise<T[]>;
  put<T extends CacheRow>(store: CacheStoreName, row: T): Promise<void>;
  delete(store: CacheStoreName, key: string): Promise<void>;
}

/** A backend kept in memory: tests, and browsers without IndexedDB. */
export function memoryBackend(): CacheBackend {
  const stores = new Map<CacheStoreName, Map<string, CacheRow>>(
    STORES.map((name) => [name, new Map()]),
  );
  const rows = (store: CacheStoreName) => stores.get(store) ?? new Map<string, CacheRow>();
  // Rows are copied in and out, as IndexedDB's structured clone does, so a
  // caller can never change a saved row by mutating what it handed over.
  const copy = <T>(value: T): T => structuredClone(value);
  return {
    get: async <T extends CacheRow>(store: CacheStoreName, key: string) => {
      const row = rows(store).get(key);
      return row === undefined ? undefined : copy(row as T);
    },
    getAll: async <T extends CacheRow>(store: CacheStoreName) =>
      [...rows(store).values()].map((row) => copy(row as T)),
    put: async <T extends CacheRow>(store: CacheStoreName, row: T) => {
      rows(store).set(row.key, copy(row));
    },
    delete: async (store, key) => {
      rows(store).delete(key);
    },
  };
}

/**
 * A failed storage call. The cache swallows every one (nothing saved is the
 * fallback), so the kind is for logs and tests, never shown to a person.
 */
function storageError(kind: string): Error {
  // i18n-ignore-next-line: an internal storage failure the cache swallows; never shown
  return new Error(`thread cache: ${kind}`);
}

/** The IndexedDB database that holds saved threads. Never holds a secret. */
export const THREAD_CACHE_DB = "rein-thread-cache";
const DB_VERSION = 1;

/**
 * A backend over IndexedDB, or null where there is none (a locked-down
 * webview, a private window that refuses storage). Opening is lazy and
 * shared; a database that fails to open makes every call fail, which the
 * cache treats as "nothing saved".
 */
export function indexedDbBackend(
  factory: IDBFactory | undefined = typeof indexedDB === "undefined" ? undefined : indexedDB,
): CacheBackend | null {
  if (!factory) return null;
  let opening: Promise<IDBDatabase> | null = null;
  const database = (): Promise<IDBDatabase> => {
    opening ??= new Promise<IDBDatabase>((resolve, reject) => {
      try {
        const request = factory.open(THREAD_CACHE_DB, DB_VERSION);
        request.onupgradeneeded = () => {
          const db = request.result;
          for (const store of STORES) {
            if (!db.objectStoreNames.contains(store)) {
              db.createObjectStore(store, { keyPath: "key" });
            }
          }
        };
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error ?? storageError("open"));
        request.onblocked = () => reject(storageError("blocked"));
      } catch (error) {
        reject(error);
      }
    }).catch((error: unknown) => {
      // A later call may try again (another tab may have finished an upgrade).
      opening = null;
      throw error;
    });
    return opening;
  };

  const run = async <T>(
    store: CacheStoreName,
    mode: IDBTransactionMode,
    work: (objects: IDBObjectStore) => IDBRequest,
  ): Promise<T> => {
    const db = await database();
    return new Promise<T>((resolve, reject) => {
      const transaction = db.transaction(store, mode);
      let result: T;
      const request = work(transaction.objectStore(store));
      request.onsuccess = () => {
        result = request.result as T;
      };
      request.onerror = () => reject(request.error ?? storageError("request"));
      transaction.oncomplete = () => resolve(result);
      transaction.onerror = () => reject(transaction.error ?? storageError("transaction"));
      transaction.onabort = () => reject(transaction.error ?? storageError("abort"));
    });
  };

  return {
    get: <T extends CacheRow>(store: CacheStoreName, key: string) =>
      run<T | undefined>(store, "readonly", (objects) => objects.get(key)),
    getAll: <T extends CacheRow>(store: CacheStoreName) =>
      run<T[]>(store, "readonly", (objects) => objects.getAll()),
    put: async <T extends CacheRow>(store: CacheStoreName, row: T) => {
      await run(store, "readwrite", (objects) => objects.put(row));
    },
    delete: async (store, key) => {
      await run(store, "readwrite", (objects) => objects.delete(key));
    },
  };
}
