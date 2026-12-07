/**
 * Per-base storage for builds served under a sub-path (ADR-098).
 *
 * The website serves two builds of this app on one origin: the demo at
 * `/demo/` (mock daemon) and the real web app at `/app/`. A browser keys
 * `localStorage`, `sessionStorage`, IndexedDB and `BroadcastChannel` by
 * origin, not path, so without this the demo could read, overwrite or clear
 * the real app's credentials, settings, drafts and sign-in state.
 *
 * Instead of renaming keys one module at a time, the build's base path
 * becomes a namespace for every one of those stores, installed once before
 * any other module runs (`main.tsx` imports `./storageBoot` first):
 *
 * - `window.localStorage` / `window.sessionStorage` become views that prefix
 *   every key with the base (`/app/rein.theme`), and only list, count and
 *   clear their own keys;
 * - `storage` events from other tabs reach the app only for its own keys,
 *   with the prefix removed, so cross-tab listeners compare plain keys;
 * - `indexedDB.open`/`deleteDatabase`/`databases` add `@<base>` to database
 *   names (`rein-secrets@/app/`) and hide every other build's databases;
 * - `BroadcastChannel` names get the same prefix.
 *
 * A build served at `/` (the desktop and phone apps, `vite dev`) installs
 * nothing, so its existing keys and databases stay exactly where they are.
 * The app registers no service worker and sets no cookies, so those need no
 * namespace; anything that adds one must scope it to the base too.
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
  localStorage?: Storage;
  sessionStorage?: Storage;
  indexedDB?: IDBFactory;
  BroadcastChannel?: typeof BroadcastChannel;
  addEventListener(type: string, listener: (event: Event) => void, capture?: boolean): void;
  dispatchEvent(event: Event): boolean;
};

const INSTALLED = Symbol.for("rein.storageNamespace");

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
 * namespace installs nothing.
 */
export function installStorageNamespace(target: NamespaceTarget, namespace: string): void {
  if (!namespace) return;
  const marked = target as { [INSTALLED]?: string };
  if (marked[INSTALLED]) return;
  marked[INSTALLED] = namespace;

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
  const forwarded = new WeakSet<Event>();
  target.addEventListener(
    "storage",
    (event) => {
      if (forwarded.has(event)) return;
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
      forwarded.add(next);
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
