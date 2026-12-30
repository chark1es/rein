/**
 * Where saved threads live (ADR-094).
 *
 * The thread cache talks to this small key-value surface instead of
 * IndexedDB directly, so its limits and eviction are tested against an
 * in-memory store and the browser store stays a thin adapter. Every store is
 * keyed by a `key` field on the row.
 */

/**
 * The caches' stores: one index row and one list per host, one row per saved
 * log; in the images' own database, one row per image and its index; and in the
 * one for unsaved IDE work, the same for each piece of it (`keptWork.ts`).
 */
export type CacheStoreName =
  | "hosts"
  | "lists"
  | "logs"
  | "targets"
  | "images"
  | "imageIndex"
  | "work"
  | "workIndex";

const STORES: readonly CacheStoreName[] = ["hosts", "lists", "logs", "targets"];
const IMAGE_STORES: readonly CacheStoreName[] = ["images", "imageIndex"];
const WORK_STORES: readonly CacheStoreName[] = ["work", "workIndex"];

/** A row in any cache store. */
export type CacheRow = { key: string };

/**
 * A row that names one filling of a database: another id means it was emptied
 * since. `at` is when that was asked for; an older build's row does not say.
 */
export type GenerationRow = CacheRow & { id: string; at?: number };
/** A row and the store it goes to. */
export type StoredRow = { store: CacheStoreName; row: CacheRow };
/** Where one row is. */
export type RowName = { store: CacheStoreName; key: string };
/** What a transaction writes and deletes. */
export type CacheChange = {
  put?: readonly StoredRow[];
  drop?: readonly RowName[];
};
/** The rows of another store, or the ones named of it, as the same transaction finds them. */
export type ReadRows = <T extends CacheRow>(store: CacheStoreName) => readonly T[];

export interface CacheBackend {
  get<T extends CacheRow>(store: CacheStoreName, key: string): Promise<T | undefined>;
  getAll<T extends CacheRow>(store: CacheStoreName): Promise<T[]>;
  put<T extends CacheRow>(store: CacheStoreName, row: T): Promise<void>;
  delete(store: CacheStoreName, key: string): Promise<void>;
  /**
   * Reads every row of `index`, and of the stores in `also`, with the single `rows` of
   * others that are too large to be read whole, and carries out what `decide` makes of
   * them, in one transaction: what it looked at is still so when its writes land,
   * whatever other tabs do. False, with nothing changed, when it answers null.
   */
  change(
    index: CacheStoreName,
    decide: (rows: readonly CacheRow[], read: ReadRows) => CacheChange | null,
    also?: readonly CacheStoreName[],
    rows?: readonly RowName[],
  ): Promise<boolean>;
  /**
   * Empties every store and leaves `row` in `store`, with those rows of it that
   * `stays` says yes to, in one transaction.
   */
  reset(
    store: CacheStoreName,
    row: GenerationRow,
    stays?: (row: CacheRow) => boolean,
  ): Promise<void>;
}

/** A backend kept in memory: tests, and browsers without IndexedDB. */
export function memoryBackend(): CacheBackend {
  const stores = new Map<CacheStoreName, Map<string, CacheRow>>(
    [...STORES, ...IMAGE_STORES, ...WORK_STORES].map((name) => [name, new Map()]),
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
    change: async (index, decide, _also, single = []) => {
      const named = (store: CacheStoreName) => single.filter((row) => row.store === store);
      const all = (store: CacheStoreName) => {
        const only = named(store).map(({ key }) => key);
        const found = [...rows(store).values()];
        return (only.length > 0 ? found.filter(({ key }) => only.includes(key)) : found).map(copy);
      };
      const change = decide(
        all(index),
        <T extends CacheRow>(store: CacheStoreName) => all(store) as T[],
      );
      for (const { store, row } of change?.put ?? []) rows(store).set(row.key, copy(row));
      for (const { store, key } of change?.drop ?? []) rows(store).delete(key);
      return change !== null;
    },
    reset: async (store, row, stays = () => false) => {
      const kept = [...rows(store).values()].filter(stays);
      for (const each of stores.values()) each.clear();
      for (const each of [...kept, row]) rows(store).set(each.key, copy(each));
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

let isClosed: () => boolean = () => false;

/** `instance.ts` says since when this page may not use what is stored ({@link guarded}). */
export function closeDatabasesWhile(ask: () => boolean): void {
  isClosed = ask;
}

/** Whether what is stored is another session's, which another window began (ADR-321). */
export const areDatabasesClosed = (): boolean => isClosed();

/**
 * A backend that answers nothing and changes nothing once the databases are closed to
 * this page. It asks as each call starts and again with the rows in hand, a change
 * inside its own transaction: what was asked for can have waited for its turn since. A
 * `reset` goes through: a page empties a database only as it ends its own session.
 */
export function guarded(backend: CacheBackend): CacheBackend {
  const ask = () => {
    if (isClosed()) throw storageError("signed out in another window");
  };
  const read = async <T>(rows: () => Promise<T>): Promise<T> => {
    ask();
    const found = await rows();
    ask();
    return found;
  };
  return {
    get: <T extends CacheRow>(store: CacheStoreName, key: string) =>
      read(() => backend.get<T>(store, key)),
    getAll: <T extends CacheRow>(store: CacheStoreName) => read(() => backend.getAll<T>(store)),
    put: (store, row) => read(() => backend.put(store, row)),
    delete: (store, key) => read(() => backend.delete(store, key)),
    change: (index, decide, also, rows) =>
      read(() =>
        backend.change(
          index,
          (found, others) => (isClosed() ? null : decide(found, others)),
          also,
          rows,
        ),
      ),
    reset: (store, row, stays) => backend.reset(store, row, stays),
  };
}

/** The IndexedDB database that holds saved threads. Never holds a secret. */
export const THREAD_CACHE_DB = "rein-thread-cache";
/** The one that holds chat images (ADR-297). */
export const IMAGE_CACHE_DB = "rein-image-cache";
/** The one that holds unsaved IDE work (ADR-309). */
export const KEPT_WORK_DB = "rein-kept-work";
const DB_VERSION = 1;

/** Which database a backend is, and whether it goes on in memory without it. */
type DatabaseOptions = {
  name: string;
  stores: readonly CacheStoreName[];
  memoryFallback: boolean;
};

const THREADS: DatabaseOptions = { name: THREAD_CACHE_DB, stores: STORES, memoryFallback: true };
/** Images held in memory are the session cache's (`blobCache.ts`), never this one's too. */
export const IMAGES: DatabaseOptions = {
  name: IMAGE_CACHE_DB,
  stores: IMAGE_STORES,
  memoryFallback: false,
};

/** Work in this page's memory is the IDE's own, and says so: never a second, silent copy. */
export const WORK: DatabaseOptions = {
  name: KEPT_WORK_DB,
  stores: WORK_STORES,
  memoryFallback: false,
};

/** Whether a storage call failed because its connection is closed. */
function isClosedConnection(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    (error as { name?: unknown }).name === "InvalidStateError"
  );
}

/**
 * A backend over IndexedDB, or null where there is none (a locked-down
 * webview, a private window that refuses storage). Opening is lazy and
 * shared; a database that fails to open makes every call fail, which the
 * cache treats as "nothing saved".
 *
 * The browser can close the connection itself (site data cleared, storage
 * pressure, a WebView backgrounded on a phone): every later transaction then
 * throws `InvalidStateError`. The connection is dropped when that happens,
 * and a call that meets a closed one opens it again, once. If that fails
 * too, the store carries on in memory for the rest of the page's life
 * instead of failing every call. A newer version opened by another tab
 * closes this connection, so it never blocks that tab's upgrade.
 */
export function indexedDbBackend(
  factory: IDBFactory | undefined = typeof indexedDB === "undefined" ? undefined : indexedDB,
  { name, stores, memoryFallback }: DatabaseOptions = THREADS,
): CacheBackend | null {
  if (!factory) return null;
  let opening: Promise<IDBDatabase> | null = null;
  /** Where calls go once IndexedDB could not be reopened. */
  let fallback: CacheBackend | null = null;
  const database = (): Promise<IDBDatabase> => {
    if (opening) return opening;
    const attempt: Promise<IDBDatabase> = new Promise<IDBDatabase>((resolve, reject) => {
      try {
        const request = factory.open(name, DB_VERSION);
        request.onupgradeneeded = () => {
          const db = request.result;
          for (const store of stores) {
            if (!db.objectStoreNames.contains(store)) {
              db.createObjectStore(store, { keyPath: "key" });
            }
          }
        };
        request.onsuccess = () => {
          const db = request.result;
          // Closed by the browser: the next call opens a new connection.
          db.onclose = () => {
            if (opening === attempt) opening = null;
          };
          // Another tab is upgrading or deleting the database: let it.
          db.onversionchange = () => {
            db.close();
            if (opening === attempt) opening = null;
          };
          resolve(db);
        };
        request.onerror = () => reject(request.error ?? storageError("open"));
        request.onblocked = () => reject(storageError("blocked"));
      } catch (error) {
        reject(error);
      }
    }).catch((error: unknown) => {
      // A later call may try again (another tab may have finished an upgrade).
      if (opening === attempt) opening = null;
      throw error;
    });
    opening = attempt;
    return attempt;
  };

  const transact = <T>(
    db: IDBDatabase,
    store: CacheStoreName,
    mode: IDBTransactionMode,
    work: (objects: IDBObjectStore) => IDBRequest,
  ): Promise<T> =>
    new Promise<T>((resolve, reject) => {
      // Throws `InvalidStateError` on a connection the browser closed.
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

  /** One read-write transaction over every store; `work` may add requests as earlier ones answer. */
  const transactAll = (
    db: IDBDatabase,
    work: (objects: (store: CacheStoreName) => IDBObjectStore) => void,
  ): Promise<void> =>
    new Promise<void>((resolve, reject) => {
      const transaction = db.transaction([...stores], "readwrite");
      transaction.oncomplete = () => resolve();
      transaction.onerror = () => reject(transaction.error ?? storageError("transaction"));
      transaction.onabort = () => reject(transaction.error ?? storageError("abort"));
      work((store) => transaction.objectStore(store));
    });

  const run = async <T>(
    attempt: (db: IDBDatabase) => Promise<T>,
    inMemory: (memory: CacheBackend) => Promise<T>,
  ): Promise<T> => {
    if (fallback) return inMemory(fallback);
    const pending = database();
    const db = await pending;
    try {
      return await attempt(db);
    } catch (error) {
      if (!isClosedConnection(error)) throw error;
      // The connection was closed under us: open a new one, once.
      if (opening === pending) opening = null;
      let reopened: IDBDatabase;
      try {
        reopened = await database();
      } catch (openError) {
        if (!memoryFallback) throw openError;
        // IndexedDB will not open again: the rest of this page keeps rows in memory.
        fallback ??= memoryBackend();
        return inMemory(fallback);
      }
      try {
        return await attempt(reopened);
      } catch (retryError) {
        // Any other failure (a full quota, an abort) is this one request's,
        // reported as before; only a connection closed again gives up on it.
        if (!isClosedConnection(retryError) || !memoryFallback) throw retryError;
        fallback ??= memoryBackend();
        return inMemory(fallback);
      }
    }
  };

  return {
    get: <T extends CacheRow>(store: CacheStoreName, key: string) =>
      run<T | undefined>(
        (db) => transact(db, store, "readonly", (objects) => objects.get(key)),
        (memory) => memory.get<T>(store, key),
      ),
    getAll: <T extends CacheRow>(store: CacheStoreName) =>
      run<T[]>(
        (db) => transact(db, store, "readonly", (objects) => objects.getAll()),
        (memory) => memory.getAll<T>(store),
      ),
    put: async <T extends CacheRow>(store: CacheStoreName, row: T) => {
      await run<unknown>(
        (db) => transact(db, store, "readwrite", (objects) => objects.put(row)),
        (memory) => memory.put(store, row),
      );
    },
    delete: async (store, key) => {
      await run<unknown>(
        (db) => transact(db, store, "readwrite", (objects) => objects.delete(key)),
        (memory) => memory.delete(store, key),
      );
    },
    change: (index, decide, also = [], single = []) =>
      run(
        async (db) => {
          let changed = false;
          await transactAll(db, (objects) => {
            const asked = [...new Set([index, ...also])];
            const found = new Map<CacheStoreName, CacheRow[]>();
            const read = (store: CacheStoreName) => found.get(store) ?? [];
            let left = asked.length + single.length;
            const add = (store: CacheStoreName, rows: readonly CacheRow[]) => {
              found.set(store, [...read(store), ...rows]);
              left -= 1;
              if (left > 0) return;
              const change = decide(read(index), read as ReadRows);
              if (!change) return;
              for (const { store, row } of change.put ?? []) objects(store).put(row);
              for (const { store, key } of change.drop ?? []) objects(store).delete(key);
              changed = true;
            };
            for (const each of asked) {
              const all = objects(each).getAll();
              all.onsuccess = () => add(each, all.result as CacheRow[]);
            }
            for (const { store, key } of single) {
              const one = objects(store).get(key);
              one.onsuccess = () => add(store, one.result ? [one.result as CacheRow] : []);
            }
          });
          return changed;
        },
        (memory) => memory.change(index, decide, also, single),
      ),
    reset: (store, row, stays = () => false) =>
      run(
        (db) =>
          transactAll(db, (objects) => {
            const all = objects(store).getAll();
            all.onsuccess = () => {
              const kept = (all.result as CacheRow[]).filter(stays);
              for (const each of stores) objects(each).clear();
              for (const each of [...kept, row]) objects(store).put(each);
            };
          }),
        (memory) => memory.reset(store, row, stays),
      ),
  };
}
