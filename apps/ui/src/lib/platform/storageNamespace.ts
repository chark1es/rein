/**
 * Per-base storage for builds served under a sub-path (ADR-098).
 *
 * The website serves two builds of this app on one origin: the demo at
 * `/demo/` (mock daemon) and the real web app at `/app/`. A browser keys
 * `localStorage`, `sessionStorage`, IndexedDB and `BroadcastChannel` by
 * origin, not path. The security boundary between them is not here: the
 * relay serves `/demo/` in a CSP sandbox without `allow-same-origin`, so the
 * demo runs on an opaque origin with no access to this origin's storage, and
 * both builds run only their own scripts (ADR-098). What this module does is
 * keep ordinary settings from colliding:
 *
 * - On an opaque origin (the sandboxed demo) every storage call would throw
 *   a SecurityError, so the stores become memory-backed for that document:
 *   `localStorage`/`sessionStorage` are in-memory `Storage`s, `indexedDB` is
 *   absent (the secret store and thread cache already cope with that), and
 *   `BroadcastChannel` only reaches channels in the same document.
 * - Under a sub-path base, the base becomes a namespace for every store,
 *   installed once before any other module runs (`main.tsx` imports
 *   `./storageBoot` first), so two builds that do share an origin's storage
 *   never read each other's keys by accident:
 *   - `window.localStorage` / `window.sessionStorage` become views that prefix
 *     every key with the base (`/app/rein.theme`), and only list, count and
 *     clear their own keys;
 *   - `storage` events from other tabs reach the app only for its own keys,
 *     with the prefix removed, so cross-tab listeners compare plain keys;
 *   - `indexedDB.open`/`deleteDatabase`/`databases` add `@<base>` to database
 *     names (`rein-secrets@/app/`) and hide every other build's databases;
 *   - `BroadcastChannel` names get the same prefix.
 *
 * A build served at `/` (the desktop and phone apps, `vite dev`) on a normal
 * origin installs nothing, so its existing keys and databases stay exactly
 * where they are. The app registers no service worker and sets no cookies,
 * so those need no namespace; anything that adds one must scope it to the
 * base too.
 */

/** The namespace for a Vite `BASE_URL`: empty at `/`, else `/<base>/`. */
export function storageNamespaceFor(baseUrl: string | undefined): string {
  const trimmed = (baseUrl ?? "/").replace(/\/+$/, "");
  if (!trimmed || trimmed === ".") return "";
  return `${trimmed.startsWith("/") ? "" : "/"}${trimmed}/`;
}

/** The IndexedDB name a database gets under `namespace`. */
export function namespacedDatabaseName(name: string, namespace: string): string {
  return namespace ? `${name}@${namespace}` : name;
}

type NamespaceTarget = {
  origin?: string;
  localStorage?: Storage;
  sessionStorage?: Storage;
  indexedDB?: IDBFactory;
  BroadcastChannel?: typeof BroadcastChannel;
  addEventListener(type: string, listener: (event: Event) => void, capture?: boolean): void;
  dispatchEvent(event: Event): boolean;
};

const INSTALLED = Symbol.for("rein.storageNamespace");
/** The namespaces on one window, the outermost first. */
type Installed = { [INSTALLED]?: readonly string[] };
/** How many of them have taken their prefix off a `storage` event. */
const stripped = new WeakMap<Event, number>();
const MEMORY = Symbol.for("rein.storageMemory");

/** A `Storage` that lives only as long as the document. */
export function memoryStorage(): Storage {
  const map = new Map<string, string>();
  const store = {
    get length() {
      return map.size;
    },
    key: (index: number): string | null => [...map.keys()][index] ?? null,
    getItem: (key: string): string | null => map.get(String(key)) ?? null,
    setItem: (key: string, value: string): void => {
      map.set(String(key), String(value));
    },
    removeItem: (key: string): void => {
      map.delete(String(key));
    },
    clear: (): void => map.clear(),
  };
  return store as Storage;
}

/**
 * A `BroadcastChannel` that reaches only channels of the same name in this
 * document. An opaque origin has no one else to talk to, and some browsers
 * refuse the real one there.
 */
function memoryBroadcastChannel(): typeof BroadcastChannel {
  const open = new Map<string, Set<EventTarget>>();
  class MemoryBroadcastChannel extends EventTarget {
    readonly name: string;
    onmessage: ((event: MessageEvent) => void) | null = null;
    onmessageerror: ((event: MessageEvent) => void) | null = null;
    private closed = false;
    constructor(name: string) {
      super();
      this.name = String(name);
      const peers = open.get(this.name) ?? new Set();
      peers.add(this);
      open.set(this.name, peers);
    }
    postMessage(message: unknown): void {
      if (this.closed) throw new DOMException("The channel is closed.", "InvalidStateError");
      for (const peer of open.get(this.name) ?? []) {
        if (peer === this) continue;
        const target = peer as MemoryBroadcastChannel;
        queueMicrotask(() => {
          if (target.closed) return;
          const event = new MessageEvent("message", { data: structuredClone(message) });
          target.onmessage?.(event);
          target.dispatchEvent(event);
        });
      }
    }
    close(): void {
      this.closed = true;
      open.get(this.name)?.delete(this);
    }
  }
  return MemoryBroadcastChannel as unknown as typeof BroadcastChannel;
}

/** Whether `target`'s storage areas throw on access (an opaque origin does). */
function storageBlocked(target: NamespaceTarget, area: "localStorage" | "sessionStorage"): boolean {
  try {
    void target[area];
    return false;
  } catch {
    return true;
  }
}

/**
 * Makes storage memory-backed where the browser refuses it: on an opaque
 * origin (`origin === "null"`, the relay's sandboxed `/demo/`) every store,
 * and elsewhere any storage area whose access throws. True when the
 * document's origin is opaque, so nothing persists and there is nothing to
 * namespace. Idempotent.
 */
export function installMemoryStorage(target: NamespaceTarget): boolean {
  const opaque = target.origin === "null";
  const marked = target as { [MEMORY]?: boolean };
  if (marked[MEMORY]) return opaque;
  for (const area of ["localStorage", "sessionStorage"] as const) {
    if (opaque || storageBlocked(target, area)) {
      define(target, area, memoryStorage());
      marked[MEMORY] = true;
    }
  }
  if (opaque) {
    define(target, "indexedDB", undefined);
    define(target, "BroadcastChannel", memoryBroadcastChannel());
    marked[MEMORY] = true;
  }
  return opaque;
}

/** Wraps `inner` so every key lives under `prefix`. */
export function namespacedStorage(inner: Storage, prefix: string): Storage {
  const own = (): string[] => {
    const keys: string[] = [];
    for (let index = 0; index < inner.length; index += 1) {
      const key = inner.key(index);
      if (key?.startsWith(prefix)) keys.push(key.slice(prefix.length));
    }
    return keys;
  };
  const view = {
    get length() {
      return own().length;
    },
    key(index: number): string | null {
      return own()[index] ?? null;
    },
    getItem(key: string): string | null {
      return inner.getItem(prefix + key);
    },
    setItem(key: string, value: string): void {
      inner.setItem(prefix + key, String(value));
    },
    removeItem(key: string): void {
      inner.removeItem(prefix + key);
    },
    clear(): void {
      for (const key of own()) inner.removeItem(prefix + key);
    },
  };
  return view as Storage;
}

function namespacedIndexedDb(inner: IDBFactory, namespace: string): IDBFactory {
  const suffix = `@${namespace}`;
  const factory: Partial<IDBFactory> = {
    open: (name: string, version?: number) =>
      version === undefined
        ? inner.open(namespacedDatabaseName(name, namespace))
        : inner.open(namespacedDatabaseName(name, namespace), version),
    deleteDatabase: (name: string) => inner.deleteDatabase(namespacedDatabaseName(name, namespace)),
    cmp: (first: unknown, second: unknown) => inner.cmp(first, second),
  };
  if (typeof inner.databases === "function") {
    factory.databases = async () =>
      (await inner.databases()).flatMap((info) =>
        info.name?.endsWith(suffix) ? [{ ...info, name: info.name.slice(0, -suffix.length) }] : [],
      );
  }
  return factory as IDBFactory;
}

function define(target: object, name: string, value: unknown): void {
  Object.defineProperty(target, name, { configurable: true, enumerable: true, get: () => value });
}

/**
 * Installs `namespace` on `target` (normally `window`). Idempotent; an empty
 * namespace installs nothing. A second one lies inside the first: the demo of a
 * build that has its own.
 */
export function installStorageNamespace(target: NamespaceTarget, namespace: string): void {
  if (!namespace) return;
  const marked = target as Installed;
  const outer = marked[INSTALLED] ?? [];
  if (outer.includes(namespace)) return;
  marked[INSTALLED] = [...outer, namespace];
  const depth = outer.length;

  const areas = new Map<Storage, Storage>();
  for (const area of ["localStorage", "sessionStorage"] as const) {
    let inner: Storage | undefined;
    try {
      inner = target[area];
    } catch {
      // A locked-down browser throws on access; the app already copes.
      continue;
    }
    if (!inner) continue;
    const view = namespacedStorage(inner, namespace);
    areas.set(inner, view);
    define(target, area, view);
  }

  // Other tabs' writes arrive as trusted `storage` events with the raw key.
  // This listener is registered before any of the app's, in the capture
  // phase, so it can stop the raw event and hand the app its own key instead.
  target.addEventListener(
    "storage",
    (event) => {
      if ((stripped.get(event) ?? 0) > depth) return;
      const change = event as StorageEvent;
      if (change.storageArea && !areas.has(change.storageArea)) return;
      event.stopImmediatePropagation();
      const key = change.key;
      if (key !== null && !key.startsWith(namespace)) return;
      const next = new StorageEvent("storage", {
        key: key === null ? null : key.slice(namespace.length),
        oldValue: change.oldValue,
        newValue: change.newValue,
        url: change.url,
      });
      stripped.set(next, depth + 1);
      target.dispatchEvent(next);
    },
    true,
  );

  if (target.indexedDB)
    define(target, "indexedDB", namespacedIndexedDb(target.indexedDB, namespace));

  const Channel = target.BroadcastChannel;
  if (typeof Channel === "function") {
    define(
      target,
      "BroadcastChannel",
      class extends Channel {
        constructor(name: string) {
          super(namespace + name);
        }
      },
    );
  }
}
