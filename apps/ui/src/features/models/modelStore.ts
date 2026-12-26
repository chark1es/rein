import { useSyncExternalStore } from "react";

import type { HarnessKind, HarnessModel, HarnessModelCatalog, ProtoError } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { onHarnessModelsFrame } from "@/lib/client/frames";
import { store as appStore, getClient, onClientChange } from "@/lib/store/appStore";

/**
 * Model lists for every harness (and every configured ACP agent) on the
 * connected daemon.
 *
 * The daemon detects them natively at startup and caches them, so the store
 * asks once as soon as the connection comes online (and again after every
 * reconnect) and then follows `harness_models_event` frames. Pickers read from
 * here and never wait on a request.
 *
 * A reply and an event can arrive in either order, so every copy of a
 * catalogue carries the daemon's `revision` and the store keeps the higher
 * one. Revisions only compare within one connection: each daemon starts its
 * own count, so a catalogue from an earlier connection (a restarted daemon,
 * another host) always gives way to one from the current connection. If a
 * catalogue is still detecting after the slowest probe's deadline (an event
 * lost to a dropped link, say), the store re-reads the list once.
 */
export type ModelState = {
  /** Catalogues by {@link catalogKey}. */
  catalogs: Partial<Record<string, HarnessModelCatalog>>;
  /** The daemon answered at least once. */
  loaded: boolean;
  /** The last list request failed (an older daemon, or a dropped link). */
  error: ProtoError | null;
};

const initialState: ModelState = { catalogs: {}, loaded: false, error: null };

/**
 * How long a catalogue may stay detecting before the store re-reads the
 * list: a little past the daemon's slowest probe deadline (an ACP session,
 * 45 s).
 */
export const STUCK_REREAD_MS = 50_000;

/** Where one list lives: the harness, or `acp:<agent id>` for a configured agent. */
export function catalogKey(harness: HarnessKind, agentId?: string | null): string {
  return harness === "acp" ? `acp:${agentId ?? ""}` : harness;
}

function keyOf(catalog: HarnessModelCatalog): string {
  return catalogKey(catalog.harness, catalog.agent_id);
}

type Listener = () => void;

let state = initialState;
const listeners = new Set<Listener>();

function setState(next: ModelState): void {
  state = next;
  for (const listener of listeners) listener();
}

export function getModelState(): ModelState {
  return state;
}

export function useModels<T>(selector: (value: ModelState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

/** The cached catalogue for one harness or agent, if the daemon reported it. */
export function catalogFor(
  harness: HarnessKind,
  agentId?: string | null,
  value: ModelState = state,
): HarnessModelCatalog | undefined {
  return value.catalogs[catalogKey(harness, agentId)];
}

/** The detected models for one harness or agent; empty until detection finishes. */
export function modelsFor(
  harness: HarnessKind,
  agentId?: string | null,
  value: ModelState = state,
): HarnessModel[] {
  return catalogFor(harness, agentId, value)?.models ?? [];
}

const NO_MODELS: HarnessModel[] = [];

/** The detected models for one harness or agent, following the store. */
export function useHarnessModels(harness: HarnessKind, agentId?: string | null): HarnessModel[] {
  return useModels((value) => value.catalogs[catalogKey(harness, agentId)]?.models ?? NO_MODELS);
}

/**
 * Whether a list's first read is still running, so a picker shows placeholder
 * rows for it: the daemon has not answered yet (and the request has not
 * failed), or the list is still detecting with nothing in it. A list the
 * daemon's answer left out is not coming.
 */
export function listDetecting(
  catalog: HarnessModelCatalog | undefined,
  value: Pick<ModelState, "loaded" | "error">,
): boolean {
  return catalog
    ? catalog.status === "detecting" && catalog.models.length === 0
    : !value.loaded && value.error === null;
}

/** The model a detected list says about `id`, if it lists it. */
export function detectedModel(
  models: readonly HarnessModel[],
  id: string,
): HarnessModel | undefined {
  return models.find((model) => model.id === id);
}

/**
 * Bumped every time the connection comes online. Each stored catalogue
 * remembers the connection it came from.
 */
let epoch = 0;
let catalogEpochs: Partial<Record<string, number>> = {};
/** The connection whose full read last ended, in an answer or an error. */
let readEpoch = -1;

/**
 * Whether `next`, from connection `from`, should replace the stored copy:
 * always over one from an earlier connection, never over an older revision
 * from this one.
 */
function isNewer(
  next: HarnessModelCatalog,
  current: HarnessModelCatalog | undefined,
  from: number,
): boolean {
  if (!current) return true;
  if ((catalogEpochs[keyOf(next)] ?? -1) < from) return true;
  return next.revision >= current.revision;
}

/** A detection is still running (or has never finished) for this catalogue. */
export function isDetecting(catalog: HarnessModelCatalog | undefined): boolean {
  return catalog !== undefined && (catalog.refreshing || catalog.status === "detecting");
}

/**
 * How far one list has been read on the current connection:
 *
 * - `waiting`: nothing yet. Any copy held is another connection's, and may be
 *   another computer's.
 * - `detecting`: a copy that a running detection may still change.
 * - `settled`: the current computer's list is ready.
 * - `absent`: the read ended without a list from this computer. A cached
 *   list from another connection cannot supply a prompt link's model.
 *
 * Stricter than {@link listDetecting}, which only decides placeholder rows: this
 * is for saying that a model is not offered.
 */
export type ListProgress = "waiting" | "detecting" | "settled" | "absent";

export function listProgress(
  harness: HarnessKind,
  agentId?: string | null,
  value: ModelState = state,
): ListProgress {
  const key = catalogKey(harness, agentId);
  const catalog = value.catalogs[key];
  if (catalog && catalogEpochs[key] === epoch) {
    return isDetecting(catalog) ? "detecting" : "settled";
  }
  // The daemon answered without this list, or could not answer.
  return readEpoch === epoch ? "absent" : "waiting";
}

/** Applies one catalogue from an event, unless the store holds a newer copy. */
export function applyCatalog(catalog: HarnessModelCatalog): void {
  const key = keyOf(catalog);
  if (!isNewer(catalog, state.catalogs[key], epoch)) return;
  catalogEpochs = { ...catalogEpochs, [key]: epoch };
  setState({ ...state, catalogs: { ...state.catalogs, [key]: catalog } });
  armStuckReread();
}

let stuckTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Schedules one re-read if anything is still detecting. The re-read itself
 * never re-arms the timer, so a daemon that stays silent is asked once, not
 * polled; the next event or refresh arms it again.
 */
function armStuckReread(): void {
  if (stuckTimer !== null) return;
  if (!Object.values(state.catalogs).some(isDetecting)) return;
  stuckTimer = setTimeout(() => {
    stuckTimer = null;
    if (Object.values(state.catalogs).some(isDetecting)) void loadModels({ rearm: false });
  }, STUCK_REREAD_MS);
}

/**
 * Reads every cached catalogue. With `refresh`, asks the daemon to detect
 * again (one harness, one configured ACP agent, or all); the reply is still
 * the cache, marked `refreshing`, and the results follow as events.
 */
export async function loadModels(
  options: { refresh?: boolean; harness?: HarnessKind; agentId?: string; rearm?: boolean } = {},
): Promise<void> {
  const from = epoch;
  try {
    const response = await getClient().request({
      type: "list_harness_models",
      host: null,
      refresh: options.refresh ?? false,
      harness: options.harness ?? null,
      ...(options.agentId ? { agent_id: options.agentId } : {}),
    });
    if (response.type !== "harness_models") return;
    // A reply to a request sent on an earlier connection is stale.
    if (from !== epoch) return;
    // An event may have overtaken this reply; keep the newer copy. A full
    // read also drops lists only an earlier connection reported (another
    // daemon's harnesses, a removed agent).
    const catalogs: ModelState["catalogs"] = {};
    const epochs: Partial<Record<string, number>> = {};
    for (const [key, catalog] of Object.entries(state.catalogs)) {
      if (!catalog) continue;
      const stamped = catalogEpochs[key] ?? -1;
      if (options.harness === undefined && stamped < from) continue;
      catalogs[key] = catalog;
      epochs[key] = stamped;
    }
    for (const catalog of response.catalogs ?? []) {
      const key = keyOf(catalog);
      if (isNewer(catalog, catalogs[key], from)) {
        catalogs[key] = catalog;
        epochs[key] = from;
      }
    }
    catalogEpochs = epochs;
    if (options.harness === undefined) readEpoch = from;
    setState({ catalogs, loaded: true, error: null });
    if (options.rearm !== false) armStuckReread();
  } catch (error) {
    if (from !== epoch) return;
    if (options.harness === undefined) readEpoch = from;
    setState({ ...state, loaded: true, error: toProtoError(error) });
  }
}

/**
 * Manual refresh from a picker. The daemon re-detects in the background; a
 * configured ACP agent's picker re-probes only that agent, and only for a
 * device that may run it.
 */
export function refreshModels(harness?: HarnessKind, agentId?: string | null): Promise<void> {
  return loadModels({
    refresh: true,
    ...(harness ? { harness } : {}),
    ...(harness === "acp" && agentId ? { agentId } : {}),
  });
}

let unsubscribeFrames: (() => void) | null = null;
let unsubscribeApp: (() => void) | null = null;
let unsubscribeClient: (() => void) | null = null;

/**
 * Starts following the daemon's model lists for the life of the app.
 *
 * Called once at startup: the first read goes out the moment the connection
 * is online, not when a picker first opens.
 */
export function startModelWatch(): void {
  if (unsubscribeFrames) return;
  unsubscribeFrames = onHarnessModelsFrame(applyCatalog);
  let wasOnline = false;
  const check = () => {
    const online = appStore.getState().connection.status === "online";
    if (online && !wasOnline) {
      // A new connection, possibly to another daemon whose revisions
      // restart below the ones held: it answers afresh.
      epoch += 1;
      void loadModels();
    }
    wasOnline = online;
  };
  unsubscribeApp = appStore.subscribe(check);
  // Another computer came to the front already online (ADR-115): its lists
  // are another daemon's, read afresh as after a new connection.
  unsubscribeClient = onClientChange(() => {
    epoch += 1;
    if (appStore.getState().connection.status === "online") void loadModels();
  });
  check();
}

/** Test helper: start from `overrides`, as if read on the current connection. */
export function resetModelStoreForTests(overrides: Partial<ModelState> = {}): void {
  unsubscribeFrames?.();
  unsubscribeApp?.();
  unsubscribeClient?.();
  unsubscribeFrames = null;
  unsubscribeApp = null;
  unsubscribeClient = null;
  if (stuckTimer !== null) clearTimeout(stuckTimer);
  stuckTimer = null;
  epoch = 0;
  catalogEpochs = Object.fromEntries(
    Object.keys(overrides.catalogs ?? {}).map((key) => [key, 0]),
  ) as Partial<Record<string, number>>;
  state = { ...initialState, ...overrides };
  readEpoch = state.loaded || state.error !== null ? epoch : -1;
  for (const listener of listeners) listener();
}
