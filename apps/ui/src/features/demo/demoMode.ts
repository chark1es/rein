/**
 * Demo mode (ADR-069): the whole app runs on this device against the mock
 * daemon and a mock Connect account, so an app reviewer can try rein without
 * a computer running `reind`. Nothing goes over the network for app data.
 *
 * The switch is the relay URL: `demo.example.com` (`example.com` is reserved
 * by IANA, so it can never be a real rein-connect deployment).
 *
 * This module is read synchronously while the app boots, before any store
 * exists, so it imports nothing that reads storage when it loads.
 *
 * The demo has storage of its own (ADR-321): from its first import on, the page
 * that runs it sees only keys and databases under {@link DEMO_NAMESPACE}. It
 * finds nothing of the real session, neither its drafts nor what is kept of its
 * computers, and changes nothing of it. One `localStorage` record, outside that
 * namespace, says that the next start runs it. Leaving removes both, at the start
 * after, when the demo's page has written its last. A page decides once, at its
 * start, which of the two it is, whatever another tab enters or leaves later.
 *
 * The hosted web app (ADR-098) never runs the demo in its own document: it
 * holds real credentials, and the demo belongs in the relay's sandboxed
 * `/demo/`. There the switch sends the page to `/demo/`, when the relay
 * serves one, and writes nothing; a demo record left by an earlier build is
 * removed at start-up.
 */

import { isHostedWeb } from "@/lib/platform/hosted";
import {
  readSessionState,
  removeSessionState,
  writeSessionState,
} from "@/lib/platform/sessionState";
import { installStorageNamespace, namespacedStorage } from "@/lib/platform/storageNamespace";
import { withBase } from "@/lib/router";

export const DEMO_HOST = "demo.example.com";
export const DEMO_CONNECT_URL = `https://${DEMO_HOST}`;
/** The mock daemon's scenario for demo mode: one computer, one project. */
export const DEMO_SCENARIO = "demo";

const DEMO_KEY = "rein.demo";
/** What the demo's keys begin with, and its databases' names end with. */
export const DEMO_NAMESPACE = "rein-demo/";
/** The relay URL to show again after the demo, for one start in this tab. */
const RETURN_URL_KEY = "rein.demo.return-connect-url";

type DemoPhase = "entering" | "active" | "exiting";

type DemoRecord = {
  phase: DemoPhase;
  /** The relay URL in the field before the demo URL replaced it. */
  previousConnectUrl: string | null;
  /**
   * The real session's `localStorage`, from a build that ran the demo in its
   * place: it is put back.
   */
  snapshot?: Record<string, string>;
};

/** Whether this page runs the demo, decided at its start; null before that. */
let runsDemo: boolean | null = null;
/** The real session's storage, where the record is, while this page has the demo's. */
let outside: Storage | null = null;

/**
 * Whether a typed relay URL is the demo switch.
 *
 * Accepts `demo.example.com` with or without `https://` (or `http://`) and
 * trailing slashes, in any case. Any other host, path or port is not the demo.
 */
export function isDemoConnectUrl(raw: string | null | undefined): boolean {
  if (typeof raw !== "string") return false;
  const value = raw
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, "")
    .replace(/\/+$/, "");
  return value === DEMO_HOST;
}

function storage(): Storage | null {
  try {
    return outside ?? (typeof window === "undefined" ? null : window.localStorage);
  } catch {
    return null;
  }
}

function readRecord(): DemoRecord | null {
  const raw = (() => {
    try {
      return storage()?.getItem(DEMO_KEY) ?? null;
    } catch {
      return null;
    }
  })();
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<DemoRecord>;
    if (parsed.phase !== "entering" && parsed.phase !== "active" && parsed.phase !== "exiting") {
      return null;
    }
    return {
      phase: parsed.phase,
      previousConnectUrl:
        typeof parsed.previousConnectUrl === "string" ? parsed.previousConnectUrl : null,
      ...(parsed.snapshot && typeof parsed.snapshot === "object"
        ? { snapshot: parsed.snapshot }
        : {}),
    };
  } catch {
    return null;
  }
}

function writeRecord(record: DemoRecord): boolean {
  try {
    const store = storage();
    if (!store) return false;
    store.setItem(DEMO_KEY, JSON.stringify(record));
    return true;
  } catch {
    return false;
  }
}

function removeRecord(): void {
  try {
    storage()?.removeItem(DEMO_KEY);
  } catch {
    // Nothing stored, nothing to remove.
  }
}

/** Whether this start runs the demo. Cheap enough to ask on every call. */
export function isDemoMode(): boolean {
  // The hosted app never runs the demo in its own document (ADR-098).
  if (isHostedWeb()) return false;
  return runsDemo ?? readRecord()?.phase === "active";
}

/**
 * Finishes a demo switch at start-up; `features/demo/boot.ts` runs it before
 * any other module reads storage.
 *
 * Entering turns the demo on, in storage of its own. Where the record cannot be
 * written the demo stays off. Exiting removes what the demo stored, and leaves
 * the earlier relay URL for the sign-in form to show.
 *
 * The hosted app (ADR-098) has no demo to enter or keep: a record an earlier
 * build left, in any phase, is removed with its snapshot and never
 * activated. Nothing else changes: the snapshot is older than whatever the
 * real app saved since, so putting it back (or clearing storage first) could
 * only lose newer settings.
 */
export function settleDemoStorage(): void {
  const record = readRecord();
  runsDemo = false;
  if (!record) return;
  if (isHostedWeb()) {
    removeRecord();
    return;
  }
  const store = storage();
  if (!store) return;
  // An earlier build's demo wrote over the real session. Until all of that is
  // back, the record keeps it, and this start is the demo's, which touches none.
  const isBack = !record.snapshot || putBack(store, record.snapshot);
  if (record.phase === "exiting" && isBack) {
    leaveDemo(record);
    return;
  }
  if (isBack && (record.phase === "entering" || record.snapshot)) {
    const { previousConnectUrl } = record;
    if (!writeRecord({ phase: "active", previousConnectUrl })) {
      removeRecord();
      return;
    }
    // What a tab still in the demo wrote after the last one left it.
    emptyDemoKeys();
  }
  outside = store;
  installStorageNamespace(window, DEMO_NAMESPACE);
  runsDemo = true;
}

/**
 * Puts the real session's storage back, beside the record that has it. False when
 * storage did not take all of it: doing it again starts over, and loses nothing.
 */
function putBack(store: Storage, snapshot: Record<string, string>): boolean {
  try {
    const keys = Array.from({ length: store.length }, (_, index) => store.key(index));
    for (const key of keys) {
      // First what the demo added, for the room it takes.
      if (key !== null && key !== DEMO_KEY && !(key in snapshot)) store.removeItem(key);
    }
    for (const [key, value] of Object.entries(snapshot)) {
      if (key !== DEMO_KEY && store.getItem(key) !== value) store.setItem(key, value);
    }
    return true;
  } catch {
    return false;
  }
}

function emptyDemoKeys(): void {
  for (const area of [storage, () => window.sessionStorage]) {
    try {
      const inner = area();
      if (inner) namespacedStorage(inner, DEMO_NAMESPACE).clear();
    } catch {
      // Refused: nothing could be written there either.
    }
  }
}

/** Removes everything the demo stored. For a page that does not run it. */
function leaveDemo({ previousConnectUrl }: DemoRecord): void {
  removeRecord();
  emptyDemoKeys();
  void emptyDemoDatabases().catch(() => undefined);
  if (previousConnectUrl && !isDemoConnectUrl(previousConnectUrl)) {
    writeSessionState(RETURN_URL_KEY, previousConnectUrl);
  }
}

async function emptyDemoDatabases(): Promise<void> {
  // Not every browser lists them; what is left there is sample data.
  const all = (await window.indexedDB?.databases?.()) ?? [];
  for (const { name } of all) {
    if (name?.endsWith(`@${DEMO_NAMESPACE}`)) window.indexedDB.deleteDatabase(name);
  }
}

/** The relay URL from before the demo, once, right after leaving it. */
export function takeDemoReturnUrl(): string | null {
  const url = readSessionState(RETURN_URL_KEY);
  if (url !== null) removeSessionState(RETURN_URL_KEY);
  return url;
}

/** Where the relay serves the sandboxed demo, beside the hosted app (ADR-098). */
export const SANDBOXED_DEMO_PATH = "/demo/";

/**
 * How the app restarts into or out of the demo. A full start, so nothing that
 * was running against the real session (or the demo) carries over. It stays
 * inside this build's base, so a build under a sub-path restarts into
 * itself. Tests replace `restart` and `openSandbox`.
 */
export const demoNavigation = {
  restart(): void {
    if (typeof window === "undefined") return;
    const url = new URL(window.location.href);
    url.pathname = withBase("/");
    url.hash = "";
    // A `?connect=demo.example.com` boot link would only enter the demo again.
    if (isDemoConnectUrl(url.searchParams.get("connect"))) url.searchParams.delete("connect");
    window.location.replace(url.toString());
  },
  /**
   * Sends the top-level page to the relay's sandboxed demo, once the relay
   * says it serves one. A relay that serves only the app has no `/demo/`:
   * the page stays put and a toast says so, rather than land on a 404.
   */
  openSandbox(): void {
    if (typeof window === "undefined") return;
    const target = new URL(SANDBOXED_DEMO_PATH, window.location.origin);
    void sandboxedDemoServed(target).then((served) => {
      if (served) window.location.replace(target.toString());
      else void sayNoSandboxedDemo();
    });
  },
};

/**
 * Whether the relay serves the sandboxed demo at `target`: a same-origin
 * `HEAD` of its `index.html`, which the app's `connect-src 'self'` allows.
 * The relay answers 404 when its web directory has no `demo/` (its fallback
 * never counts the site's root page). Never throws.
 */
async function sandboxedDemoServed(target: URL): Promise<boolean> {
  try {
    const response = await fetch(new URL("index.html", target), {
      method: "HEAD",
      cache: "no-store",
      credentials: "omit",
    });
    return response.ok;
  } catch {
    return false;
  }
}

/**
 * Says this relay hosts no demo. Loaded when needed: this module is read
 * before anything else at start-up and imports nothing that reads storage.
 */
async function sayNoSandboxedDemo(): Promise<void> {
  const [{ pushToast }, { i18n }] = await Promise.all([
    import("@/lib/toast"),
    import("@/lib/i18n"),
  ]);
  pushToast({ variant: "error", title: i18n.t("shell:demo.notOnRelay") });
}

/**
 * Turns the demo on and restarts the app into it.
 *
 * `previousConnectUrl` is the relay URL to show again on exit. Resolves
 * whether the switch was recorded; the restart follows when it was.
 *
 * The hosted app (ADR-098) writes nothing: it sends the page to the
 * sandboxed `/demo/`, which keeps its storage in memory, or says the relay
 * has none.
 */
export function enterDemoMode(previousConnectUrl: string | null): boolean {
  if (isHostedWeb()) {
    demoNavigation.openSandbox();
    return true;
  }
  if (isDemoMode()) return true;
  const previous =
    previousConnectUrl && !isDemoConnectUrl(previousConnectUrl) ? previousConnectUrl : null;
  if (!writeRecord({ phase: "entering", previousConnectUrl: previous })) return false;
  demoNavigation.restart();
  return true;
}

/** Leaves the demo: the next start is the real session's again. */
export function exitDemoMode(): void {
  const record = readRecord();
  if (!record) return;
  if (record.phase === "entering") {
    // Never started: there is nothing of the demo to wipe.
    removeRecord();
  } else if (!writeRecord({ ...record, phase: "exiting" })) {
    // Storage refused the marker: the next start is the real session's all the
    // same, unless that is still in the record alone.
    const store = storage();
    if (!record.snapshot || (store && putBack(store, record.snapshot))) leaveDemo(record);
  }
  demoNavigation.restart();
}
