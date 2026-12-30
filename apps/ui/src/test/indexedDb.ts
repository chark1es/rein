/**
 * A small in-memory IndexedDB for tests that exercise the web secret store.
 *
 * It covers the calls `lib/platform/secrets.ts` makes (open with an upgrade,
 * `get`, `getAll`, `count`, `put`, `delete`, `databases`, `deleteDatabase`)
 * and fires events asynchronously, like a browser does. `failWrites` makes
 * every write to one database's store fail, so a test can stand in for a
 * quota error or a blocked profile.
 *
 * `holdConnection` stands in for another tab (an h4rn 1.3 tab) that keeps a
 * connection open and ignores `versionchange`. While one is held, a
 * `deleteDatabase` of that name fires `blocked` and stays queued, and every
 * later `open` of the name waits behind it without firing any event, as the
 * IndexedDB connection queue does. Releasing the hold lets the delete finish
 * and then the queued opens.
 */

type Row = Record<string, unknown>;

type FakeStore = { keyPath: string; rows: Map<unknown, Row> };

type FakeDatabase = { stores: Map<string, FakeStore> };

type Handlers = {
  onsuccess: (() => void) | null;
  onerror: (() => void) | null;
  onblocked: (() => void) | null;
  result: unknown;
  error: Error | null;
};

function request(): Handlers {
  return { onsuccess: null, onerror: null, onblocked: null, result: undefined, error: null };
}

export type FakeIndexedDb = {
  factory: IDBFactory;
  databases: Map<string, FakeDatabase>;
  /** Makes writes to `store` in database `name` fail from now on. */
  failWrites(name: string, store: string): void;
  /** Lets writes to `store` in database `name` succeed again. */
  allowWrites(name: string, store: string): void;
  /** The next write to `name` lands, but the page is told that it failed. */
  loseNextAnswer(name: string): void;
  /** The rows of one store, or undefined when the database or store is missing. */
  rows(name: string, store: string): Map<unknown, Row> | undefined;
  /** Keeps a connection to `name` open, like another tab; returns its release. */
  holdConnection(name: string): () => void;
  /**
   * Closes every connection to `name`, as a browser does on its own: with a
   * `close` event, or without one, so that only the next transaction tells.
   */
  closeByBrowser(name: string, say: boolean): void;
  /** Tells every connection to `name` that another tab wants to upgrade it. */
  versionChange(name: string): void;
  /** Connections to `name` opened through the factory and not yet closed. */
  openConnections(name: string): number;
  /** How many `deleteDatabase` calls the factory received. */
  deleteCalls(): number;
};

export function fakeIndexedDb(): FakeIndexedDb {
  const databases = new Map<string, FakeDatabase>();
  const failing = new Set<string>();
  const losing = new Set<string>();
  const held = new Map<string, number>();
  const open = new Map<string, number>();
  /** Per name: a queued delete, and the opens waiting behind it. */
  const queued = new Map<string, Array<() => void>>();
  /** The connections handed out, by name. */
  const handed = new Map<string, IDBDatabase[]>();
  let deletes = 0;

  const bump = (counts: Map<string, number>, name: string, by: number) =>
    counts.set(name, (counts.get(name) ?? 0) + by);

  function connection(name: string, database: FakeDatabase): IDBDatabase {
    let closed = false;
    const transaction = (storeNames: string | string[], mode: IDBTransactionMode) => {
      if (closed) {
        // i18n-ignore-next-line: a test fake's own error, never shown to a person
        throw new DOMException("The database connection is closing.", "InvalidStateError");
      }
      const pending: Array<() => void> = [];
      const tx = {
        error: null as Error | null,
        oncomplete: null as (() => void) | null,
        onerror: null as (() => void) | null,
        onabort: null as (() => void) | null,
        objectStore(requested: string) {
          if (![storeNames].flat().includes(requested)) {
            // i18n-ignore-next-line: a test fake's own error, never shown to a person
            throw new Error(`store ${requested} not in transaction`);
          }
          const store = database.stores.get(requested);
          // i18n-ignore-next-line: a test fake's own error, never shown to a person
          if (!store) throw new Error(`no store ${requested}`);
          const run = (work: () => unknown, write: boolean) => {
            const req = request();
            pending.push(() => {
              if (write && (mode !== "readwrite" || failing.has(`${name}/${requested}`))) {
                // i18n-ignore-next-line: a test fake's own error, never shown to a person
                req.error = new Error("write refused");
                tx.error = req.error;
                req.onerror?.();
                return;
              }
              req.result = work();
              req.onsuccess?.();
            });
            return req;
          };
          return {
            get: (key: unknown) => run(() => store.rows.get(key), false),
            getAll: () => run(() => [...store.rows.values()], false),
            count: () => run(() => store.rows.size, false),
            put: (row: Row) =>
              run(() => {
                store.rows.set(row[store.keyPath], row);
                return row[store.keyPath];
              }, true),
            delete: (key: unknown) => run(() => store.rows.delete(key), true),
            clear: () => run(() => store.rows.clear(), true),
          };
        },
      };
      setTimeout(() => {
        const before = [storeNames].flat().flatMap((name) => {
          const store = database.stores.get(name);
          return store ? [{ store, rows: new Map(store.rows) }] : [];
        });
        for (const step of pending) step();
        if (tx.error) {
          // All of a transaction or none of it.
          for (const { store, rows } of before) store.rows = rows;
          tx.onerror?.();
        } else if (mode === "readwrite" && losing.delete(name)) {
          // i18n-ignore-next-line: a test fake's own error, never shown to a person
          tx.error = new Error("the answer was lost");
          tx.onerror?.();
        } else {
          tx.oncomplete?.();
        }
      }, 0);
      return tx;
    };
    const close = () => {
      if (closed) return;
      closed = true;
      bump(open, name, -1);
    };
    const made = {
      onclose: null,
      onversionchange: null,
      objectStoreNames: { contains: (store: string) => database.stores.has(store) },
      createObjectStore: (store: string, options: { keyPath: string }) => {
        database.stores.set(store, { keyPath: options.keyPath, rows: new Map() });
      },
      transaction,
      close,
    } as unknown as IDBDatabase;
    handed.set(name, [...(handed.get(name) ?? []), made]);
    return made;
  }

  function finishOpen(name: string, req: Handlers & { onupgradeneeded: (() => void) | null }) {
    let database = databases.get(name);
    const created = database === undefined;
    if (!database) {
      database = { stores: new Map() };
      databases.set(name, database);
    }
    bump(open, name, 1);
    req.result = connection(name, database);
    if (created) req.onupgradeneeded?.();
    req.onsuccess?.();
  }

  const factory = {
    open(name: string) {
      const req = request() as Handlers & { onupgradeneeded: (() => void) | null };
      req.onupgradeneeded = null;
      const waiting = queued.get(name);
      if (waiting) {
        // Behind a queued delete: no event fires until it finishes.
        waiting.push(() => finishOpen(name, req));
      } else {
        setTimeout(() => finishOpen(name, req), 0);
      }
      return req;
    },
    databases: async () => [...databases.keys()].map((name) => ({ name, version: 1 })),
    deleteDatabase(name: string) {
      deletes += 1;
      const req = request();
      if ((held.get(name) ?? 0) > 0) {
        queued.set(name, []);
        setTimeout(() => req.onblocked?.(), 0);
        return req;
      }
      databases.delete(name);
      setTimeout(() => req.onsuccess?.(), 0);
      return req;
    },
  } as unknown as IDBFactory;

  function release(name: string) {
    bump(held, name, -1);
    if ((held.get(name) ?? 0) > 0) return;
    const waiting = queued.get(name);
    if (!waiting) return;
    queued.delete(name);
    databases.delete(name);
    setTimeout(() => {
      for (const next of waiting) next();
    }, 0);
  }

  return {
    factory,
    databases,
    failWrites: (name, store) => failing.add(`${name}/${store}`),
    loseNextAnswer: (name) => void losing.add(name),
    allowWrites: (name, store) => failing.delete(`${name}/${store}`),
    rows: (name, store) => databases.get(name)?.stores.get(store)?.rows,
    holdConnection(name) {
      bump(held, name, 1);
      let released = false;
      return () => {
        if (released) return;
        released = true;
        release(name);
      };
    },
    closeByBrowser(name, say) {
      for (const database of handed.get(name) ?? []) {
        database.close();
        if (say) database.onclose?.(new Event("close"));
      }
    },
    versionChange(name) {
      for (const database of handed.get(name) ?? []) {
        database.onversionchange?.(new Event("versionchange") as IDBVersionChangeEvent);
      }
    },
    openConnections: (name) => open.get(name) ?? 0,
    deleteCalls: () => deletes,
  };
}
