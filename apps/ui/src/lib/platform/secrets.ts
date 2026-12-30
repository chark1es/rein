/**
 * One platform secret store for every credential the view handles.
 *
 * The UI is a view over the daemon (ADR-001), so the only secrets it ever
 * touches are the values it moves between the daemon, rein-connect and the
 * platform. They all go through this module:
 *
 * - Tauri mobile: Android Keystore / iOS Keychain behind `secret_*` (ADR-016).
 * - Tauri desktop: the OS keychain behind `keychain_*` (ADR-016).
 * - Web: AES-GCM envelopes in IndexedDB under a non-extractable CryptoKey.
 *   The browser has no OS keychain, so this is the strongest at-rest store it
 *   can offer; `localStorage` and `sessionStorage` never see a secret
 *   (ADR-038).
 *
 * Reads are asynchronous, but boot needs a few values synchronously (for
 * example `readBootConfig`). `prepareSecrets()` loads them once before React
 * mounts and `peekSecret()` then answers from an in-memory cache. Writes made
 * after boot update the cache immediately and persist in the background.
 */

import { i18n } from "@/lib/i18n";
import {
  currentKey,
  LEGACY_KEYCHAIN_SERVICE,
  LEGACY_SECRET_DB,
  legacyKey,
  OLDEST_KEYCHAIN_SERVICE,
} from "@/lib/legacy";
import type { BootDaemonLink } from "./daemonLink";
import { hostedRefusesPairing, hostedRefusesSavedPairing, isHostedWeb } from "./hosted";

const SERVICE = "rein";
const DB_NAME = "rein-secrets";
const DB_VERSION = 1;
const RECORD_STORE = "records";
const META_STORE = "meta";
const WRAP_KEY_ID = "wrap";

/** Keys boot needs synchronously. Dynamic per-machine keys load on demand. */
const KNOWN_KEYS = [
  "rein.token",
  "rein.pairing",
  "rein.remote.credentials",
  "rein.secure.identity",
  "rein.secure.pin",
  "rein.secure.pending",
  "rein.secure.session",
  "rein.secure.pairing-uri",
] as const;

const TOKEN_KEY = "rein.token";
/** The local daemon's URL and token as one record (the phone's `rein://connect` pairing). */
const DAEMON_PAIRING_KEY = "rein.pairing";
const PAIRING_URI_KEY = "rein.secure.pairing-uri";
const PENDING_KEY = "rein.secure.pending";
const PIN_KEY = "rein.secure.pin";

const OLDEST_KEYCHAIN_ACCOUNT = "credentials";
/** The desktop keychain entry from before ADR-038, carried into `rein.remote.credentials`. */
const OLDEST_SLOT = { service: OLDEST_KEYCHAIN_SERVICE, account: OLDEST_KEYCHAIN_ACCOUNT };

type TauriInternals = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
};

/**
 * What the phone shells' `secret_get` answers. The Rust command returns
 * `Option<String>`, so the value arrives bare: the string, or `null` when
 * nothing is stored. Builds through 2.4.0 read `.value` off that string,
 * always got "nothing stored", and so the phone came back signed out, as a
 * new device, after every cold start (ADR-100, amended). The `{ value }` form is the
 * native plugin's own answer, accepted in case a shell ever passes it on.
 */
function secretGetValue(response: unknown): string | null | undefined {
  if (response === null || response === undefined) return null;
  if (typeof response === "string") return response;
  if (typeof response === "object" && "value" in response) {
    const { value } = response as { value: unknown };
    if (value === null || value === undefined) return null;
    if (typeof value === "string") return value;
  }
  // Anything else is a shell this build does not understand: unreadable,
  // never "absent", which would make a new device key (ADR-100).
  return undefined;
}

export type SecretShell = "mobile" | "desktop" | "web";

/**
 * How long start and sign-out wait on 1.x's `h4rn-secrets` database. A 1.3
 * tab still open on the same origin, or a deletion queued behind one, can hold
 * an open of it indefinitely; the app must start and sign out regardless.
 */
const LEGACY_DB_TIMEOUT_MS = 1500;
let legacyTimeoutMs = LEGACY_DB_TIMEOUT_MS;

const memory = new Map<string, string>();
/**
 * Per key, how many explicit writes and deletes this page load has started.
 * A write that prepared its value under an older generation was superseded
 * and must not land: otherwise a carry-over or `setSecret` that finishes
 * after a sign-out would bring the credential back.
 */
const generations = new Map<string, number>();
/**
 * Whether the browser's secret database could not be opened or read when
 * this page loaded, as opposed to holding nothing. Then a key missing from
 * the cache is not "absent": `getSecretStrict` reads the database again
 * and, failing that, throws (ADR-100).
 */
let webStoreFailed = false;
/** Notified when a secret could not be saved after every retry (ADR-100). */
const notSavedListeners = new Set<(key: string) => void>();
/** Notified when a key reported not saved is saved after all. */
const savedListeners = new Set<(key: string) => void>();
/** Keys reported not saved, until a later write of them lands. */
const unsavedKeys = new Set<string>();
let prepared: Promise<void> | null = null;
let webDb: Promise<IDBDatabase | null> | null = null;
/**
 * The browser store's wrapping key, by the connection it was read through: the
 * key, `null` when there is none and none could be made, or `undefined` when
 * it could not be read. That last one is never kept, so the next call asks
 * again (ADR-100). A connection opened after the first was closed reads its
 * own: the browser may have emptied the store meanwhile, and a record sealed
 * under a key that is no longer in it could never be read back.
 */
let webKeys = new WeakMap<IDBDatabase, Promise<CryptoKey | null | undefined>>();
/**
 * The `?pair=` this page was opened with, stripped from the address bar and
 * never stored here: `preparePlatform` decodes it in full and only offers it
 * (ADR-230).
 */
let bootPairing: string | null = null;
/**
 * The `?daemon=` and `?token=` values a browser tab was opened with, taken
 * off the address bar and never stored here: `preparePlatform` measures them
 * against what the tab uses and only offers a change (ADR-230).
 */
let bootDaemonLink: BootDaemonLink | null = null;

function internals(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  return typeof candidate?.invoke === "function" ? candidate : null;
}

/** Which secret backend this page can use. */
export function secretShell(): SecretShell {
  const shell = internals();
  if (!shell) return "web";
  return /Android|iPhone|iPad|iPod/i.test(window.navigator.userAgent) ? "mobile" : "desktop";
}

/**
 * Whether this page's own address may choose its daemon: true in the desktop
 * and phone shells, whose boot URL the shell itself writes (ADR-220) on an
 * origin no outside page can open. False in a browser tab, which anything
 * can link to: there `?daemon=` and `?token=` are only offered (ADR-230).
 */
export function addressBarIsTrusted(): boolean {
  return secretShell() !== "web";
}

/**
 * Whether this page leaves `key` alone entirely: in the hosted web app
 * (ADR-098), the plaintext local-daemon bootstrap (`rein.token` and the
 * `rein.pairing` record that carries it). That mode dials a daemon's
 * loopback `/ws` socket with a bearer token, which a page on the relay can
 * never use, so the hosted store never reads, writes or deletes either key,
 * whichever tab, link or earlier build put it there. False in every other
 * build.
 */
function hostedLeavesAlone(key: string): boolean {
  return (key === TOKEN_KEY || key === DAEMON_PAIRING_KEY) && isHostedWeb();
}

/** The cached value, available synchronously after `prepareSecrets()`. */
export function peekSecret(key: string): string | null {
  if (hostedLeavesAlone(key)) return null;
  return memory.get(key) ?? null;
}

/**
 * A synchronous write for callback paths that cannot await.
 *
 * The cache updates now and the backend write is best-effort; every caller
 * that can await should prefer `setSecret`.
 */
export function rememberSecret(key: string, value: string): void {
  if (hostedLeavesAlone(key) || hostedRefuses(key, value)) return;
  memory.set(key, value);
  void persist(key, value);
}

/** A synchronous delete, mirroring `rememberSecret`. */
export function forgetSecret(key: string): void {
  if (hostedLeavesAlone(key)) return;
  memory.delete(key);
  void erase(key);
}

/**
 * Drops what this page holds of `key`, a write of it still on its way included,
 * and leaves the stored one: another window's sign-in may own that by now.
 */
export function letGoOfSecret(key: string): void {
  if (hostedLeavesAlone(key)) return;
  nextGeneration(key);
  memory.delete(key);
}

/** Reads one secret, or `null` when it was never stored. */
export async function getSecret(key: string): Promise<string | null> {
  await prepareSecrets();
  if (hostedLeavesAlone(key)) return null;
  if (memory.has(key)) return memory.get(key) ?? null;
  const since = generation(key);
  const value = await readCarryingOver(key);
  // A write or delete made during the read is newer than what was read.
  if (generation(key) !== since) return memory.get(key) ?? null;
  if (value !== null) memory.set(key, value);
  return value;
}

/** Thrown by `getSecretStrict` for a key the store could not read. */
export class SecretUnreadableError extends Error {
  constructor(readonly key: string) {
    super(i18n.t("shell:secureStorage.readFailed"));
    this.name = "SecretUnreadableError";
  }
}

/** Waits between strict reads of a native store that failed to answer. */
const STRICT_READ_RETRY_MS = [150, 600] as const;

/**
 * Reads one secret, telling "never stored" (`null`) from "the store could
 * not answer" (throws {@link SecretUnreadableError}, after retrying).
 *
 * For values whose absence starts something new: the device's key (a new
 * key is a new device on rein-connect) and the rein-connect session (none
 * means signed out). With `getSecret`, a keystore hiccup at start read as
 * "none", and the app made a new device or showed itself signed out.
 */
export async function getSecretStrict(key: string): Promise<string | null> {
  await prepareSecrets();
  if (hostedLeavesAlone(key)) return null;
  if (memory.has(key)) return memory.get(key) ?? null;
  const web = secretShell() === "web";
  // The browser loaded its whole store at start: a key it read cleanly and
  // did not find is absent. A page with no IndexedDB at all (the demo's
  // opaque origin) keeps secrets in memory by design.
  if (web && (!webStoreFailed || typeof indexedDB === "undefined")) return null;
  for (let attempt = 0; ; attempt += 1) {
    const since = generation(key);
    const value = web ? await readWebSecretFromDisk(key) : await tryReadSlot(currentSlot(key));
    // A write or delete made during the read is newer than what was read.
    if (generation(key) !== since) return memory.get(key) ?? null;
    if (value !== undefined) {
      if (value !== null) {
        memory.set(key, value);
        return value;
      }
      // No current entry: a 1.x copy may still be carried over.
      return web ? null : getSecret(key);
    }
    const wait = STRICT_READ_RETRY_MS[attempt];
    if (wait === undefined) break;
    await new Promise((resolve) => setTimeout(resolve, wait));
  }
  throw new SecretUnreadableError(key);
}

/**
 * Calls `listener` with the key of a secret that could not be saved, after
 * every retry: what the page holds in memory will be gone at the next start
 * (ADR-100). Returns the unsubscribe.
 */
export function onSecretNotSaved(listener: (key: string) => void): () => void {
  notSavedListeners.add(listener);
  return () => notSavedListeners.delete(listener);
}

/**
 * Calls `listener` with the key of a secret reported not saved
 * (`onSecretNotSaved`) once a later write of it lands. Returns the
 * unsubscribe.
 */
export function onSecretSaved(listener: (key: string) => void): () => void {
  savedListeners.add(listener);
  return () => savedListeners.delete(listener);
}

/**
 * Reads one secret from the store itself, past this page's cache, and
 * caches what it finds. Another tab or window of the same build may have
 * written it since this page loaded (a rotated rein-connect session, ADR-100).
 * Null when it is not stored or can't be read now.
 */
export async function readSecretFresh(key: string): Promise<string | null> {
  await prepareSecrets();
  if (hostedLeavesAlone(key)) return null;
  const since = generation(key);
  const value =
    secretShell() === "web"
      ? await readWebSecretFromDisk(key)
      : await tryReadSlot(currentSlot(key));
  if (value === undefined) return memory.get(key) ?? null;
  // A write or delete made here during the read is newer than what was read.
  if (generation(key) !== since) return memory.get(key) ?? null;
  if (value === null) {
    memory.delete(key);
  } else {
    memory.set(key, value);
  }
  return value;
}

/** Stores one secret and makes it visible to later synchronous reads. */
export async function setSecret(key: string, value: string): Promise<void> {
  await prepareSecrets();
  if (hostedLeavesAlone(key) || hostedRefuses(key, value)) return;
  memory.set(key, value);
  await persist(key, value);
}

/** Removes one secret; a missing entry is not an error. */
export async function deleteSecret(key: string): Promise<void> {
  await prepareSecrets();
  if (hostedLeavesAlone(key)) return;
  memory.delete(key);
  await erase(key);
}

/**
 * Loads every secret boot may need and migrates legacy browser storage.
 *
 * Safe to call more than once; only the first call performs work. Failures are
 * swallowed so a locked-down keychain degrades to this page load instead of
 * blocking the app.
 */
export function prepareSecrets(): Promise<void> {
  prepared ??= loadAll().catch(() => undefined);
  return prepared;
}

/** Clears the in-memory cache between tests. */
export function resetSecretStoreForTests(): void {
  memory.clear();
  webStoreFailed = false;
  saveRetryMs = SAVE_RETRY_MS;
  notSavedListeners.clear();
  savedListeners.clear();
  unsavedKeys.clear();
  generations.clear();
  prepared = null;
  lastOrder = 0;
  webDb = null;
  webKeys = new WeakMap();
  legacyTimeoutMs = LEGACY_DB_TIMEOUT_MS;
  bootPairing = null;
  bootDaemonLink = null;
}

/**
 * The `?pair=` this page was opened with, once, or null. Boot stripped it
 * from the address bar and stored nothing, in every build: any page can link
 * here with a pairing for its own computer. The caller decodes it with the
 * same check as Add a computer (`readDirectLink`) and offers it there; only
 * the person's yes stores it (ADR-230).
 */
export function takeBootPairing(): string | null {
  const raw = bootPairing;
  bootPairing = null;
  return raw;
}

/**
 * The `?daemon=` / `?token=` a browser tab was opened with, once, or null.
 * Boot stripped both from the address bar and stored neither: any page can
 * link here with its own daemon. The caller measures them against what the
 * tab uses (`readBrowserDaemonLink`) and offers a change; only the person's
 * yes stores it (ADR-230). Always null in the desktop and phone shells and
 * the hosted web app.
 */
export function takeBootDaemonLink(): BootDaemonLink | null {
  const link = bootDaemonLink;
  bootDaemonLink = null;
  return link;
}

/**
 * The one gate for a direct pairing in the hosted web app (ADR-098). A
 * pairing URI, pending pairing or pin whose only direct path is a plain
 * `ws://` socket can never be opened from the page (`connect-src 'self'
 * wss:`), so it is never stored: every writer (the `?pair=` bootstrap, Add a
 * computer, a launch link, the secure client's pending save) goes through
 * here, and the value already stored stays as it was. False in every other
 * build.
 */
function hostedRefuses(key: string, value: string): boolean {
  if (key === PAIRING_URI_KEY) return hostedRefusesPairing(value);
  if (key === PENDING_KEY || key === PIN_KEY) return hostedRefusesSavedPairing(value);
  return false;
}

/**
 * Drops what an earlier hosted build saved that the page can never open: a
 * direct pairing whose only path is `ws://`. Without this a reload would keep
 * selecting a computer it cannot reach. A pin the dropped pending pairing was
 * going to replace stays, so the previous computer is still the one in use.
 * Inert outside the hosted build.
 */
async function dropUnreachableHostedTargets(): Promise<void> {
  for (const key of [PAIRING_URI_KEY, PENDING_KEY, PIN_KEY]) {
    const value = memory.get(key);
    if (value !== undefined && hostedRefuses(key, value)) {
      memory.delete(key);
      await erase(key);
    }
  }
}

/** Shortens the wait on 1.x's database so tests of a stuck one run fast. */
export function setLegacyDatabaseTimeoutForTests(ms: number): void {
  legacyTimeoutMs = ms;
}

async function loadAll(): Promise<void> {
  const shell = secretShell();
  if (shell === "web") {
    await loadWebSecrets();
    await migrateLegacyWebSecrets();
  } else {
    await loadNativeSecrets(shell);
  }
  await migrateLegacyBrowserStorage();
  if (shell === "desktop") await migrateLegacyKeychain();
  if (shell === "web" && typeof window !== "undefined") await dropUnreachableHostedTargets();
  await ingestBootSecrets();
}

/**
 * Loads the known keys from a native store. Each read is a round trip through
 * the shell, and nothing connects before the last one, so they run together.
 *
 * A desktop keychain may first have to ask the person to unlock it. One read
 * goes ahead alone there, so a locked keychain asks once and not once per
 * key; if it goes unanswered, the others follow one at a time.
 */
async function loadNativeSecrets(shell: SecretShell): Promise<void> {
  /** False when the store could not answer for `key`. */
  const load = async (key: string): Promise<boolean> => {
    const since = generation(key);
    const current = await tryReadSlot(currentSlot(key));
    // Not absent, only out of reach for now: never carried over from 1.x
    // over it, and asked again when it is needed (`getSecretStrict`).
    if (current === undefined) return false;
    const value = current ?? (await readCarryingOver(key));
    // A write or delete made during the read is newer than what was read.
    if (value !== null && generation(key) === since) memory.set(key, value);
    return true;
  };
  const [first, ...rest] = KNOWN_KEYS;
  if (shell === "desktop" && !(await load(first))) {
    for (const key of rest) await load(key);
    return;
  }
  await Promise.all((shell === "desktop" ? rest : KNOWN_KEYS).map(load));
}

/**
 * The field names of a direct (`e`, `a`, `d`, `p`, `l`) and a rein-connect
 * (`c`, `m`, `k`, `e`, `p`) pairing link: what an unencoded `?pair=` leaves
 * behind as page parameters. No page parameter of the app uses these names.
 */
const SPLIT_PAIRING_FIELDS = ["e", "a", "d", "p", "l", "c", "m", "k"] as const;

/**
 * Moves secrets that arrived in the address bar out of it.
 *
 * `?token=` and `?daemon=` are the plaintext local-daemon bootstrap and
 * `?pair=` carries a one-time pairing URI (PSK included). Secrets are read
 * once and removed from the visible URL so they cannot leak through history,
 * screenshots or a copied link (ADR-038).
 *
 * - In the desktop and phone shells the shell wrote the URL itself (ADR-220):
 *   the token is persisted and `?daemon=` stays, as boot reads it there.
 * - In a browser tab anything can link here, so neither is stored or kept:
 *   both are held in memory for `preparePlatform`, which offers a change on
 *   Add a computer and stores nothing before the person's yes
 *   (`takeBootDaemonLink`, ADR-230). A `?pair=` in the same link wins: a
 *   pairing link carries no daemon token, so the two are never offered
 *   together.
 * - The hosted web app (ADR-098) drops both unread.
 *
 * A `?pair=` is never stored: it is held in memory for `preparePlatform`,
 * which offers it on Add a computer and stores nothing before the person's
 * yes (`takeBootPairing`, ADR-230).
 */
async function ingestBootSecrets(): Promise<void> {
  if (typeof window === "undefined") return;
  try {
    const url = new URL(window.location.href);
    let changed = false;
    if (!addressBarIsTrusted()) {
      // A browser tab: the address bar never chooses the daemon. Every
      // value is taken off it (duplicates too); the hosted web app drops
      // them unread (ADR-098), any other tab only offers them (ADR-230).
      const daemons = url.searchParams.getAll("daemon");
      const tokens = url.searchParams.getAll("token");
      if (daemons.length > 0 || tokens.length > 0) {
        url.searchParams.delete("daemon");
        url.searchParams.delete("token");
        changed = true;
        if (!isHostedWeb() && !url.searchParams.has("pair")) {
          bootDaemonLink = { daemons, tokens };
        }
      }
    }
    // Only a shell's own boot URL still has a `?token=` here (ADR-220).
    const token = url.searchParams.get("token");
    if (token) {
      memory.set(TOKEN_KEY, token);
      await persist(TOKEN_KEY, token);
      url.searchParams.delete("token");
      changed = true;
    }
    if (url.searchParams.has("pair")) {
      const pairing = url.searchParams.get("pair");
      // A link from outside only offers a computer (ADR-230): never stored
      // here, so it cannot select a computer behind the person's back.
      if (pairing) bootPairing = pairing;
      url.searchParams.delete("pair");
      // A `rein://pair?e=…&d=…&p=…` pasted unencoded splits into outer
      // parameters: the one-time secret would stay in the address bar and
      // history. Every pairing field name goes with `pair`, even an empty one.
      for (const name of SPLIT_PAIRING_FIELDS) url.searchParams.delete(name);
      changed = true;
    }
    if (changed) {
      window.history.replaceState({}, "", `${url.pathname}${url.search}${url.hash}`);
    }
  } catch {
    // A URL that cannot be rewritten still boots from the cached value.
  }
}

// ---------------------------------------------------------------------------
// Backend selection
// ---------------------------------------------------------------------------

/** Where one entry lives in a native store: 1.x used other names. */
type Slot = { service: string; account: string };

function currentSlot(key: string): Slot {
  return { service: SERVICE, account: key };
}

/**
 * Where 1.x kept the same secret: the `h4rn` keychain service and an
 * `h4rn.*` account (ADR-066). Null for a key 1.x never had.
 */
function legacySlot(key: string): Slot | null {
  const account = legacyKey(key);
  return account === null ? null : { service: LEGACY_KEYCHAIN_SERVICE, account };
}

async function readBackend(key: string): Promise<string | null> {
  const shell = secretShell();
  if (shell === "web") return readWebSecret(key);
  return readSlot(currentSlot(key));
}

/**
 * Reads a secret, carrying a 1.x copy over: read the rein entry, else the
 * h4rn one; a legacy hit is written under the rein name and deleted only
 * after that write succeeded (ADR-066).
 */
async function readCarryingOver(key: string): Promise<string | null> {
  const since = generation(key);
  const value = await readBackend(key);
  if (value !== null || secretShell() === "web") return value;
  const legacy = legacySlot(key);
  if (legacy === null) return null;
  const old = await readSlot(legacy);
  if (old === null) return null;
  // Written or cleared while the old entry was read: the copy is stale.
  if (generation(key) !== since) return null;
  if (await writeSlot(currentSlot(key), old)) await deleteSlot(legacy);
  return old;
}

async function readSlot(slot: Slot): Promise<string | null> {
  return (await tryReadSlot(slot)) ?? null;
}

/**
 * Reads one native entry: its value, `null` when there is none, or
 * `undefined` when the store failed to answer.
 */
async function tryReadSlot(slot: Slot): Promise<string | null | undefined> {
  const shell = secretShell();
  const shellInternals = internals();
  if (shell === "web" || !shellInternals) return null;
  try {
    if (shell === "mobile") {
      const response = await shellInternals.invoke<unknown>("secret_get", {
        key: slot.account,
      });
      return secretGetValue(response);
    }
    return await shellInternals.invoke<string | null>("keychain_get", slot);
  } catch {
    return undefined;
  }
}

/** Writes one native entry; false when the store refused it. */
async function writeSlot(slot: Slot, value: string): Promise<boolean> {
  const shell = secretShell();
  const shellInternals = internals();
  if (shell === "web" || !shellInternals) return false;
  try {
    if (shell === "mobile") {
      await shellInternals.invoke("secret_set", { key: slot.account, value });
    } else {
      await shellInternals.invoke("keychain_set", { ...slot, secret: value });
    }
    return true;
  } catch {
    return false;
  }
}

async function deleteSlot(slot: Slot): Promise<void> {
  const shell = secretShell();
  const shellInternals = internals();
  if (shell === "web" || !shellInternals) return;
  try {
    if (shell === "mobile") {
      await shellInternals.invoke("secret_delete", { key: slot.account });
    } else {
      await shellInternals.invoke("keychain_delete", slot);
    }
  } catch {
    // Ignore: a missing entry is not an error.
  }
}

/** The number of explicit writes and deletes of `key` started so far. */
function generation(key: string): number {
  return generations.get(key) ?? 0;
}

/** Starts a new explicit write or delete of `key`; returns its generation. */
function nextGeneration(key: string): number {
  const next = generation(key) + 1;
  generations.set(key, next);
  return next;
}

/**
 * Orders the writes and deletes of every tab of a browser by when they were
 * asked for. The number is taken, for all tabs, before anything is awaited; a
 * record keeps the one it was written with, and a cleared key the one it was
 * cleared with. A try that comes late then sees, inside its own transaction,
 * that a newer sign-in or sign-out was made meanwhile, and leaves it alone.
 * `generations` does the same within this page alone.
 */
const ORDER_KEY = "rein.secrets.order";
/** The highest number this page has seen, should `localStorage` lose it. */
let lastOrder = 0;

function seenOrder(order: number | undefined): void {
  if (order !== undefined && order > lastOrder) lastOrder = order;
}

function nextOrder(): number {
  // One page has the shells' keychains, and a store in memory, to itself.
  if (secretShell() !== "web" || typeof indexedDB === "undefined") return 0;
  try {
    seenOrder(Number(window.localStorage.getItem(ORDER_KEY)) || 0);
  } catch {
    // This page's own order still holds.
  }
  lastOrder += 1;
  try {
    window.localStorage.setItem(ORDER_KEY, String(lastOrder));
  } catch {
    // As above.
  }
  return lastOrder;
}

/** Waits before each new try at a write the store refused (ADR-100). */
const SAVE_RETRY_MS = [1_000, 4_000, 15_000] as const;
let saveRetryMs: readonly number[] = SAVE_RETRY_MS;

/** Shortens the save retries so tests of a refusing store run fast. */
export function setSaveRetryForTests(ms: readonly number[]): void {
  saveRetryMs = ms;
}

/**
 * Writes one value to the store; true once it is durable or superseded by a
 * newer write or delete, false when the store refused it.
 */
async function writeOnce(key: string, value: string, own: number, order: number): Promise<boolean> {
  if (generation(key) !== own) return true;
  if (secretShell() !== "web") return writeSlot(currentSlot(key), value);
  // No IndexedDB at all (the demo's opaque origin): memory is the store.
  if (typeof indexedDB === "undefined") return true;
  try {
    await writeWebSecret(key, value, order, () => generation(key) === own);
    return true;
  } catch {
    return false;
  }
}

async function persist(key: string, value: string): Promise<void> {
  if (hostedLeavesAlone(key)) return;
  // Synchronously, before any await, so a later delete supersedes this write.
  const own = nextGeneration(key);
  const order = nextOrder();
  if (await writeOnce(key, value, own, order)) {
    noteSaved(key);
    return;
  }
  // The cache still serves this page load, but a value that never reaches
  // the store is gone at the next start: a rotated sign-in lost that way
  // signs the app out (ADR-100). The store gets a few more tries in the
  // background; if it refuses them all, whoever listens says so.
  void retrySave(key, value, own, order);
}

async function retrySave(key: string, value: string, own: number, order: number): Promise<void> {
  for (const wait of saveRetryMs) {
    await new Promise((resolve) => setTimeout(resolve, wait));
    if (await writeOnce(key, value, own, order)) {
      noteSaved(key);
      return;
    }
  }
  if (generation(key) !== own) return;
  console.warn(`rein: the secure storage did not store ${key}`);
  unsavedKeys.add(key);
  for (const listener of notSavedListeners) listener(key);
}

/** A write of `key` landed: one reported not saved is saved now. */
function noteSaved(key: string): void {
  if (!unsavedKeys.delete(key)) return;
  for (const listener of savedListeners) listener(key);
}

async function erase(key: string): Promise<void> {
  if (hostedLeavesAlone(key)) return;
  // Before any await: every write prepared earlier is now superseded, and one
  // whose transaction already opened commits before this delete's (IndexedDB
  // runs overlapping read-write transactions in the order they were created).
  const own = nextGeneration(key);
  const order = nextOrder();
  if (secretShell() !== "web") {
    await deleteSlot(currentSlot(key));
    // A 1.x copy that was never carried over must not come back.
    const legacy = legacySlot(key);
    if (legacy !== null) await deleteSlot(legacy);
    // The pre-ADR-038 entry carries over into this one at every desktop
    // start, so it must go too or a sign-out would come back.
    if (key === "rein.remote.credentials" && secretShell() === "desktop") {
      await deleteSlot(OLDEST_SLOT);
    }
    return;
  }
  try {
    await deleteWebSecret(key, order);
  } catch {
    // Still stored, so it would be back at the next start.
    void retryErase(key, own, order);
  }
  await eraseLegacyWebCopies(key);
}

/** Tries a delete the browser's store refused again, as a refused write is. */
async function retryErase(key: string, own: number, order: number): Promise<void> {
  for (const wait of saveRetryMs) {
    await new Promise((resolve) => setTimeout(resolve, wait));
    // Written or cleared since: that call has the key now.
    if (generation(key) !== own) return;
    try {
      await deleteWebSecret(key, order, () => generation(key) === own);
      return;
    } catch {
      // The next try may find the store open.
    }
  }
}

/**
 * Removes every 1.x copy of a web secret that is being cleared on purpose.
 *
 * While `h4rn-secrets` still holds the old record, the next start would carry
 * it over again: a sign-out would come back on reload. So the legacy record
 * goes too, along with any `h4rn.*` / `rein.*` copy left in Web Storage. The
 * name goes on a tombstone list first, which the move honours, and comes off
 * only once the record's delete has committed; a legacy database that is slow
 * or stuck therefore never holds up the sign-out (ADR-066).
 */
async function eraseLegacyWebCopies(key: string): Promise<void> {
  const oldName = legacyKey(key);
  if (oldName === null) return;
  if (typeof window !== "undefined") {
    for (const area of ["localStorage", "sessionStorage"] as const) {
      try {
        window[area].removeItem(oldName);
        if (isLegacySecretKey(key)) window[area].removeItem(key);
      } catch {
        // A blocked storage area holds nothing to remove.
      }
    }
  }
  if (typeof indexedDB === "undefined") return;
  addTombstone(oldName);
  await withDeadline(async () => {
    if (await deleteLegacyRecords([oldName])) removeTombstones([oldName]);
  }, undefined);
}

/**
 * Deletes `names` from 1.x's database in one transaction. True once that
 * transaction committed, or when there is no such database; false when it
 * could not be opened or changed.
 */
async function deleteLegacyRecords(names: Iterable<string>): Promise<boolean> {
  try {
    if (!(await legacyWebDatabaseExists())) return true;
    const legacy = await openSecretDatabase(LEGACY_SECRET_DB, legacyTimeoutMs);
    if (!legacy) return false;
    try {
      const transaction = legacy.transaction(RECORD_STORE, "readwrite");
      const store = transaction.objectStore(RECORD_STORE);
      for (const name of names) store.delete(name);
      await transactionDone(transaction);
      return true;
    } finally {
      legacy.close();
    }
  } catch {
    return false;
  }
}

/**
 * Runs `work` for at most the legacy wait, then returns `fallback` whether or
 * not it finished. `live()` turns false at the deadline, so work that is still
 * running stops before it changes anything else.
 */
function withDeadline<T>(work: (live: () => boolean) => Promise<T>, fallback: T): Promise<T> {
  let expired = false;
  return new Promise<T>((resolve) => {
    const timer = setTimeout(() => {
      expired = true;
      resolve(fallback);
    }, legacyTimeoutMs);
    work(() => !expired).then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      () => {
        clearTimeout(timer);
        resolve(fallback);
      },
    );
  });
}

/**
 * `localStorage` key listing 1.x secret names cleared while the legacy
 * database could not be changed. Names only, never values.
 */
const TOMBSTONE_KEY = "rein.secrets.cleared-legacy";

function readTombstones(): Set<string> {
  if (typeof window === "undefined") return new Set();
  try {
    const raw = window.localStorage.getItem(TOMBSTONE_KEY);
    const parsed: unknown = raw === null ? [] : JSON.parse(raw);
    return new Set(Array.isArray(parsed) ? parsed.filter((v) => typeof v === "string") : []);
  } catch {
    return new Set();
  }
}

function addTombstone(oldName: string): void {
  if (typeof window === "undefined") return;
  try {
    const names = readTombstones();
    names.add(oldName);
    window.localStorage.setItem(TOMBSTONE_KEY, JSON.stringify([...names]));
  } catch {
    // Nowhere durable to record it; the in-memory delete still holds for this load.
  }
}

/** Drops `done` from the tombstone list; names added meanwhile stay. */
function removeTombstones(done: Iterable<string>): void {
  try {
    const names = readTombstones();
    for (const name of done) names.delete(name);
    if (names.size === 0) {
      window.localStorage.removeItem(TOMBSTONE_KEY);
    } else {
      window.localStorage.setItem(TOMBSTONE_KEY, JSON.stringify([...names]));
    }
  } catch {
    // Ignore: the list is retried on the next start.
  }
}

/** Whether 1.x's secret database exists, without creating it by opening it. */
async function legacyWebDatabaseExists(): Promise<boolean> {
  if (typeof indexedDB === "undefined") return false;
  if (typeof indexedDB.databases !== "function") return true;
  try {
    return (await indexedDB.databases()).some((info) => info.name === LEGACY_SECRET_DB);
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------------------
// Legacy browser storage
// ---------------------------------------------------------------------------

/**
 * Keys that older builds wrote to `localStorage`. They are moved into the
 * platform store and deleted, so an upgrade never leaves a token behind.
 */
function isLegacySecretKey(key: string): boolean {
  return (
    key === "rein.token" ||
    key === "rein.pairing" ||
    key === "rein.remote.credentials" ||
    key.startsWith("rein.secure.")
  );
}

async function migrateLegacyBrowserStorage(): Promise<void> {
  if (typeof window === "undefined") return;
  try {
    const legacy = window.localStorage;
    const keys: string[] = [];
    for (let index = 0; index < legacy.length; index += 1) {
      const key = legacy.key(index);
      if (key !== null && isLegacySecretKey(key) && !hostedLeavesAlone(key)) keys.push(key);
    }
    for (const key of keys) {
      const value = legacy.getItem(key);
      if (value === null) continue;
      memory.set(key, value);
      await persist(key, value);
      legacy.removeItem(key);
    }
  } catch {
    // A storage policy that blocks enumeration leaves nothing to migrate.
  }

  try {
    const session = window.sessionStorage;
    const credentials = session.getItem("rein.remote.credentials");
    if (credentials !== null) {
      memory.set("rein.remote.credentials", credentials);
      await persist("rein.remote.credentials", credentials);
      session.removeItem("rein.remote.credentials");
    }
  } catch {
    // Same as above.
  }
}

async function migrateLegacyKeychain(): Promise<void> {
  const shellInternals = internals();
  if (!shellInternals) return;
  if (memory.has("rein.remote.credentials")) {
    // A localStorage copy already won; drop the old service entry.
    await deleteLegacyKeychain(shellInternals);
    return;
  }
  try {
    const value = await shellInternals.invoke<string | null>("keychain_get", OLDEST_SLOT);
    if (!value) return;
    memory.set("rein.remote.credentials", value);
    await persist("rein.remote.credentials", value);
    await deleteLegacyKeychain(shellInternals);
  } catch {
    // No legacy entry, or a locked keychain; both are fine.
  }
}

async function deleteLegacyKeychain(shellInternals: TauriInternals): Promise<void> {
  try {
    await shellInternals.invoke("keychain_delete", OLDEST_SLOT);
  } catch {
    // Ignore.
  }
}

// ---------------------------------------------------------------------------
// Web: AES-GCM envelopes in IndexedDB
// ---------------------------------------------------------------------------

type StoredRecord = {
  key: string;
  iv: Uint8Array;
  data: ArrayBuffer;
  /** When it was asked for ({@link nextOrder}); older builds wrote none. */
  order?: number;
};

/** When a key was last cleared, kept beside the wrapping key. */
type ClearedRecord = { id: string; order: number };
const clearedId = (key: string) => `cleared:${key}`;

type WrapRecord = {
  id: string;
  key: CryptoKey;
};

function browserCrypto(): Crypto | null {
  return typeof globalThis.crypto === "undefined" ? null : globalThis.crypto;
}

/** The page's one connection to the secret database, opened when first needed. */
function openWebDatabase(): Promise<IDBDatabase | null> {
  if (webDb) return webDb;
  const opening: Promise<IDBDatabase | null> = openSecretDatabase(DB_NAME).then((database) => {
    // A database that could not be opened is tried again next time, not
    // remembered as missing for the rest of the page load.
    if (database === null) {
      retireWebDatabase(opening);
      return null;
    }
    // Closed by the browser (storage pressure, site data cleared, a tab left
    // for days): the next call opens a new connection.
    database.onclose = () => retireWebDatabase(opening);
    // Another tab is upgrading or deleting the database: let it.
    database.onversionchange = () => {
      database.close();
      retireWebDatabase(opening);
    };
    return database;
  });
  webDb = opening;
  return opening;
}

/** Drops a connection that ended, unless another one took its place already. */
function retireWebDatabase(opening: Promise<IDBDatabase | null>): void {
  if (webDb === opening) webDb = null;
}

/** Whether a call failed because the connection it was made on is closed. */
function isClosedConnection(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    (error as { name?: unknown }).name === "InvalidStateError"
  );
}

/**
 * Runs `work` on the secret database (null when it cannot be opened). A
 * browser may close the connection without saying so; every later transaction
 * on it then throws. `work` is run once more on a new connection, from the
 * start, so it reads that one's wrapping key and asks again whether what it
 * was about to write is still wanted.
 */
async function withWebDatabase<T>(work: (database: IDBDatabase | null) => Promise<T>): Promise<T> {
  const opening = openWebDatabase();
  try {
    return await work(await opening);
  } catch (error) {
    if (!isClosedConnection(error)) throw error;
    retireWebDatabase(opening);
    return work(await openWebDatabase());
  }
}

/**
 * Opens one secret database, or resolves null when it cannot be opened. With
 * `timeoutMs`, gives up after that long. A connection that arrives after the
 * caller gave up (timed out or blocked) is closed at once, so it never holds
 * up another tab's upgrade or deletion.
 */
function openSecretDatabase(name: string, timeoutMs?: number): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    if (typeof indexedDB === "undefined") {
      resolve(null);
      return;
    }
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const settle = (database: IDBDatabase | null) => {
      if (settled) {
        database?.close();
        return;
      }
      settled = true;
      if (timer !== undefined) clearTimeout(timer);
      resolve(database);
    };
    try {
      const request = indexedDB.open(name, DB_VERSION);
      request.onupgradeneeded = () => {
        const database = request.result;
        if (!database.objectStoreNames.contains(RECORD_STORE)) {
          database.createObjectStore(RECORD_STORE, { keyPath: "key" });
        }
        if (!database.objectStoreNames.contains(META_STORE)) {
          database.createObjectStore(META_STORE, { keyPath: "id" });
        }
      };
      request.onsuccess = () => settle(request.result);
      request.onerror = () => settle(null);
      request.onblocked = () => settle(null);
      if (timeoutMs !== undefined) timer = setTimeout(() => settle(null), timeoutMs);
    } catch {
      settle(null);
    }
  });
}

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () =>
      reject(request.error ?? new Error(i18n.t("shell:secureStorage.requestFailed")));
  });
}

function transactionDone(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () =>
      reject(transaction.error ?? new Error(i18n.t("shell:secureStorage.writeFailed")));
    transaction.onabort = () =>
      reject(transaction.error ?? new Error(i18n.t("shell:secureStorage.writeAborted")));
  });
}

async function wrappingKey(database: IDBDatabase): Promise<CryptoKey | null> {
  const cryptoApi = browserCrypto();
  if (!cryptoApi?.subtle) return null;
  const reading = webKeys.get(database) ?? readOrCreateWrappingKey(database, cryptoApi);
  webKeys.set(database, reading);
  const key = await reading;
  // Unreadable now, not missing: the next call asks the database again.
  if (key === undefined && webKeys.get(database) === reading) webKeys.delete(database);
  return key ?? null;
}

/**
 * The stored wrapping key, `null` when there is none, `undefined` when it
 * can't be read. Throws on a closed connection, which a new one can answer.
 */
async function readWrappingKey(database: IDBDatabase): Promise<CryptoKey | null | undefined> {
  try {
    const transaction = database.transaction(META_STORE, "readonly");
    const existing = await requestResult<WrapRecord | undefined>(
      transaction.objectStore(META_STORE).get(WRAP_KEY_ID),
    );
    return existing?.key ?? null;
  } catch (error) {
    if (isClosedConnection(error)) throw error;
    return undefined;
  }
}

/**
 * The stored wrapping key, or a new one when none is stored; `null` when one
 * could not be made, `undefined` when the stored one could not be read.
 */
function readOrCreateWrappingKey(
  database: IDBDatabase,
  cryptoApi: Crypto,
): Promise<CryptoKey | null | undefined> {
  return (async () => {
    const existing = await readWrappingKey(database);
    if (existing) return existing;
    // A key that could not be read is not a missing key: a new one would
    // leave every record sealed under the old one unreadable for good.
    if (existing === undefined) return undefined;
    try {
      const key = await cryptoApi.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, [
        "encrypt",
        "decrypt",
      ]);
      const transaction = database.transaction(META_STORE, "readwrite");
      const store = transaction.objectStore(META_STORE);
      let kept = key;
      // Another tab may have made one since the read above. The first stays:
      // what is sealed under a key that was replaced is lost.
      const made: IDBRequest<WrapRecord | undefined> = store.get(WRAP_KEY_ID);
      made.onsuccess = () => {
        if (made.result) kept = made.result.key;
        else store.put({ id: WRAP_KEY_ID, key } satisfies WrapRecord);
      };
      await transactionDone(transaction);
      return kept;
    } catch (error) {
      if (isClosedConnection(error)) throw error;
      return null;
    }
  })();
}

async function loadWebSecrets(): Promise<void> {
  // No IndexedDB at all is the memory-only store, not a failure.
  if (typeof indexedDB === "undefined") return;
  const values = await withWebDatabase(async (database) => {
    const key = database ? await wrappingKey(database) : null;
    if (!database || !key) return null;
    const meta = database.transaction(META_STORE, "readonly").objectStore(META_STORE);
    for (const row of await requestResult<Partial<ClearedRecord>[]>(meta.getAll())) {
      seenOrder(row.order);
    }
    return decryptAll(database, key);
  }).catch(() => null);
  if (values === null) {
    // The store is there but could not be read: nothing in it counts as
    // absent until it can be (`getSecretStrict`, ADR-100).
    webStoreFailed = true;
    return;
  }
  for (const [name, value] of values) {
    if (!hostedLeavesAlone(name)) memory.set(name, value);
  }
}

/**
 * Every record in one secret database that `key` can open, or `null` when the
 * store could not be read. A record that fails to decrypt is skipped (and so
 * stays where it is). Throws on a closed connection.
 */
async function decryptAll(
  database: IDBDatabase,
  key: CryptoKey,
): Promise<Map<string, string> | null> {
  const values = new Map<string, string>();
  try {
    const transaction = database.transaction(RECORD_STORE, "readonly");
    const records = await requestResult<StoredRecord[]>(
      transaction.objectStore(RECORD_STORE).getAll(),
    );
    for (const record of records) {
      seenOrder(record.order);
      try {
        const plaintext = await browserCrypto()?.subtle?.decrypt(
          {
            name: "AES-GCM",
            iv: record.iv as BufferSource,
            additionalData: new TextEncoder().encode(record.key),
          },
          key,
          record.data,
        );
        if (plaintext) values.set(record.key, new TextDecoder().decode(plaintext));
      } catch {
        // A record from another key (for example after a profile reset) is
        // skipped rather than failing the whole store.
      }
    }
  } catch (error) {
    if (isClosedConnection(error)) throw error;
    // An unavailable database degrades to memory for this page load; the
    // caller knows it read nothing.
    return null;
  }
  return values;
}

/**
 * Carries the web secrets 1.x kept in its own `h4rn-secrets` database over
 * (ADR-066): each `h4rn.*` record is stored under its `rein.*` name unless
 * one exists, and deleted from `h4rn-secrets` only after that copy committed.
 * A record that could not be read or copied stays for the next start, and
 * this page load still uses what it read.
 *
 * Records are deleted one by one and the emptied database is left in place:
 * deleting a whole database waits for every 1.3 tab that still has it open,
 * and every later open of it queues behind that wait. Every step is bounded
 * by the legacy wait, so the app starts whatever state the database is in.
 */
async function migrateLegacyWebSecrets(): Promise<void> {
  if (typeof indexedDB === "undefined") return;
  await withDeadline(moveLegacyWebSecrets, undefined);
}

async function moveLegacyWebSecrets(live: () => boolean): Promise<void> {
  // Secrets the person cleared while their 1.x record could not be deleted.
  const cleared = readTombstones();
  try {
    // Opening a database that does not exist would create it.
    if (!(await legacyWebDatabaseExists())) {
      // Nothing is left that a tombstone could keep from coming back.
      if (cleared.size > 0) removeTombstones(cleared);
      return;
    }
    const legacy = await openSecretDatabase(LEGACY_SECRET_DB, legacyTimeoutMs);
    if (!legacy) return;
    try {
      const key = await readWrappingKey(legacy);
      // Without its key nothing can be read; the records stay.
      const records = (key ? await decryptAll(legacy, key) : null) ?? new Map<string, string>();
      // Legacy names whose value is safely elsewhere, or that were cleared.
      const done = new Set(cleared);
      for (const [oldName, value] of records) {
        if (!live()) return;
        const name = currentKey(oldName);
        if (name === null || done.has(oldName) || hostedLeavesAlone(name)) continue;
        // A rein record loaded from the rein database is already durable, and
        // one written or cleared since this page loaded is newer than 1.x's.
        const since = generation(name);
        if (memory.has(name) || since > 0) {
          done.add(oldName);
          continue;
        }
        memory.set(name, value);
        try {
          // Lands only while start is still waiting and nothing wrote or
          // cleared the key meanwhile; checked again right before the write
          // transaction opens, after the encryption it awaited.
          if (
            await writeWebSecret(
              name,
              value,
              nextOrder(),
              () => live() && generation(name) === since,
            )
          ) {
            done.add(oldName);
          } else if (generation(name) !== since) {
            // A newer write or a sign-out owns the key now.
            done.add(oldName);
          }
        } catch {
          // Stays in h4rn-secrets for the next start.
        }
      }
      if (done.size === 0 || !live()) return;
      const transaction = legacy.transaction(RECORD_STORE, "readwrite");
      const store = transaction.objectStore(RECORD_STORE);
      for (const name of done) store.delete(name);
      await transactionDone(transaction);
      removeTombstones(cleared);
    } finally {
      legacy.close();
    }
  } catch {
    // What could not be deleted stays, with its tombstones, for the next start.
  }
}

async function readWebSecret(key: string): Promise<string | null> {
  return memory.get(key) ?? null;
}

/**
 * Decrypts one web record from IndexedDB itself: its value, `null` when
 * there is none, or `undefined` when the database can't be read now.
 */
async function readWebSecretFromDisk(key: string): Promise<string | null | undefined> {
  try {
    return await withWebDatabase((database) => readWebRecord(database, key));
  } catch {
    return undefined;
  }
}

async function readWebRecord(
  database: IDBDatabase | null,
  key: string,
): Promise<string | null | undefined> {
  const subtle = browserCrypto()?.subtle;
  if (!database || !subtle) return undefined;
  const wrapping = await (webKeys.get(database) ?? readWrappingKey(database));
  if (wrapping === undefined) return undefined;
  const transaction = database.transaction(RECORD_STORE, "readonly");
  const record = await requestResult<StoredRecord | undefined>(
    transaction.objectStore(RECORD_STORE).get(key),
  );
  if (!record) {
    // A store without its key never held anything, or was emptied by the
    // browser under a page that still holds the secret. The second is no
    // sign-out made in another tab, which leaves the key.
    return wrapping === null && memory.has(key) ? undefined : null;
  }
  if (wrapping === null) return undefined;
  const plaintext = await subtle.decrypt(
    {
      name: "AES-GCM",
      iv: record.iv as BufferSource,
      additionalData: new TextEncoder().encode(record.key),
    },
    wrapping,
    record.data,
  );
  return new TextDecoder().decode(plaintext);
}

/**
 * Runs `change` on the stores in one transaction, unless a write or a delete of
 * `key` asked for after `order` landed first, in any tab, or `current` says no.
 * Resolves whether it ran; throws when nothing could be stored durably.
 */
async function changeInOrder(
  database: IDBDatabase,
  key: string,
  order: number,
  current: () => boolean,
  change: (records: IDBObjectStore, meta: IDBObjectStore) => void,
): Promise<boolean> {
  const transaction = database.transaction([RECORD_STORE, META_STORE], "readwrite");
  const records = transaction.objectStore(RECORD_STORE);
  const meta = transaction.objectStore(META_STORE);
  let ran = false;
  const cleared: IDBRequest<ClearedRecord | undefined> = meta.get(clearedId(key));
  const there: IDBRequest<StoredRecord | undefined> = records.get(key);
  there.onsuccess = () => {
    const newest = Math.max(there.result?.order ?? 0, cleared.result?.order ?? 0);
    seenOrder(newest);
    if (newest > order || !current()) return;
    change(records, meta);
    ran = true;
  };
  await transactionDone(transaction);
  return ran;
}

/**
 * Commits one encrypted record; throws when it could not be stored durably.
 * Resolves false without writing when it was superseded: `current` turned
 * false, or a newer write or delete of the key landed ({@link changeInOrder}).
 */
function writeWebSecret(
  key: string,
  value: string,
  order: number,
  current: () => boolean,
): Promise<boolean> {
  return withWebDatabase(async (database) => {
    const cryptoApi = browserCrypto();
    if (!database || !cryptoApi?.subtle) {
      throw new Error(i18n.t("shell:secureStorage.unavailable"));
    }
    const wrapping = await wrappingKey(database);
    if (!wrapping) throw new Error(i18n.t("shell:secureStorage.unavailable"));
    const iv = cryptoApi.getRandomValues(new Uint8Array(12));
    const data = await cryptoApi.subtle.encrypt(
      { name: "AES-GCM", iv, additionalData: new TextEncoder().encode(key) },
      wrapping,
      new TextEncoder().encode(value),
    );
    return changeInOrder(database, key, order, current, (records) => {
      records.put({ key, iv, data, order } satisfies StoredRecord);
    });
  });
}

/** Deletes one record, unless superseded as a write is; throws when it may still be stored. */
function deleteWebSecret(
  key: string,
  order: number,
  current: () => boolean = () => true,
): Promise<void> {
  return withWebDatabase(async (database) => {
    // No IndexedDB at all: memory was the store.
    if (typeof indexedDB === "undefined") return;
    if (!database) throw new Error(i18n.t("shell:secureStorage.unavailable"));
    await changeInOrder(database, key, order, current, (records, meta) => {
      records.delete(key);
      meta.put({ id: clearedId(key), order } satisfies ClearedRecord);
    });
  });
}
