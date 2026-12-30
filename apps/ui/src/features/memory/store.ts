/**
 * Memory (ADR-085, model v2 ADR-240): the person's view of what rein remembers.
 *
 * The daemon owns every memory and decides who may see it; this store only
 * mirrors what the Memory page, the thread indicator and Settings → Memory
 * show. A daemon without memory (`hello.memory` false) refuses the requests
 * client-side, which marks memory unavailable and hides every entry point.
 * Labs → Memory off is a separate state: settings, stats, export and
 * delete-all still answer, everything else says memory is off.
 */
import { useSyncExternalStore } from "react";
import type {
  Event,
  Memory,
  MemoryAuthor,
  MemoryFilter,
  MemoryId,
  MemoryKind,
  MemoryProject,
  MemoryRequest,
  MemoryRevision,
  MemoryScopeKind,
  MemorySettingsView,
  MemoryStats,
  MemoryThreadView,
  ProtoError,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { getClient, getState, onClientChange } from "@/lib/store/appStore";

/** Which memories the list shows. */
export type MemoryView = "active" | "suggested" | "review" | "archived";

export type MemoryState = {
  /** Whether the daemon speaks memory: null until the first settings read. */
  supported: boolean | null;
  settings: MemorySettingsView | null;
  settingsLoading: boolean;
  settingsError: ProtoError | null;
  /** The list for the current view, query and filters. */
  memories: Memory[];
  nextCursor: string | null;
  suggestedCount: number;
  needsReviewCount: number;
  listLoading: boolean;
  /** True while a next page loads; the rows above stay. */
  moreLoading: boolean;
  listError: ProtoError | null;
  /** True once a list for the current view has arrived. */
  listLoaded: boolean;
  view: MemoryView;
  query: string;
  filter: {
    scopes: MemoryScopeKind[];
    kinds: MemoryKind[];
    authors: MemoryAuthor[];
    /** Only notes that name a path found missing. */
    outOfDate: boolean;
  };
  /** Memories read one by one (the detail pane), by id. */
  items: Record<string, Memory>;
  /** Ids the daemon no longer has. */
  missing: Record<string, true>;
  revisions: Record<string, MemoryRevision[]>;
  threads: Record<string, MemoryThreadView>;
  threadErrors: Record<string, ProtoError>;
  stats: MemoryStats | null;
  statsError: ProtoError | null;
  /** In-flight changes, by `id:kind`. */
  pending: Record<string, boolean>;
};

const initialState: MemoryState = {
  supported: null,
  settings: null,
  settingsLoading: false,
  settingsError: null,
  memories: [],
  nextCursor: null,
  suggestedCount: 0,
  needsReviewCount: 0,
  listLoading: false,
  moreLoading: false,
  listError: null,
  listLoaded: false,
  view: "active",
  query: "",
  filter: { scopes: [], kinds: [], authors: [], outOfDate: false },
  items: {},
  missing: {},
  revisions: {},
  threads: {},
  threadErrors: {},
  stats: null,
  statsError: null,
  pending: {},
};

let state: MemoryState = initialState;
const listeners = new Set<() => void>();

export function patchMemory(patch: Partial<MemoryState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function getMemoryState(): MemoryState {
  return state;
}

export function useMemory<T>(selector: (state: MemoryState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(initialState),
  );
}

const NO_PROJECTS: MemoryProject[] = [];

/**
 * The projects memory settings know about. Before settings load this is one
 * shared empty array, so the snapshot stays equal between reads (a fresh `[]`
 * per read makes React re-render forever).
 */
export function useMemoryProjects(): MemoryProject[] {
  return useMemory((state) => state.settings?.projects ?? NO_PROJECTS);
}

/** Whether memory is usable: the daemon speaks it and Labs → Memory is on. */
export function useMemoryOn(): boolean {
  return useMemory(
    (value) => value.supported === true && value.settings?.settings.enabled === true,
  );
}

/**
 * Whether this device may write, edit, pin, archive, delete and review
 * memories: the daemon asks for `approve` there, which a normally paired
 * device holds. A view-only device reads memory and is not shown write
 * controls at all. A daemon too old to say falls back to `editable`.
 * (Settings, export and delete-all ask for `admin`, which `editable` says;
 * Settings → Memory reads that from the view itself.)
 */
export function useMemoryCanWrite(): boolean {
  return useMemory((value) =>
    value.settings ? (value.settings.can_write ?? value.settings.editable) === true : false,
  );
}

/** Test seam: answer memory requests without a socket. */
let requester: ((request: MemoryRequest) => Promise<ResponseBody>) | null = null;

export function setMemoryRequesterForTests(
  next: ((request: MemoryRequest) => Promise<ResponseBody>) | null,
): void {
  requester = next;
}

export function resetMemoryStoreForTests(): void {
  state = initialState;
  for (const listener of listeners) listener();
}

async function send(request: MemoryRequest): Promise<ResponseBody> {
  if (requester) return requester(request);
  return getClient().request({ type: "memory", request });
}

/** Grows as another computer comes to the front. */
let computers = 0;

/**
 * {@link patchMemory} for what waits for an answer: it changes nothing once another
 * computer is in front, whose threads can have the same ids.
 */
export function patchHere(): typeof patchMemory {
  const from = computers;
  return (patch) => {
    if (from === computers) patchMemory(patch);
  };
}

/** Sends one memory request to the computer in front. */
export function sendMemoryRequest(request: MemoryRequest): Promise<ResponseBody> {
  return send(request);
}

/** The client refused it: this daemon has no memory at all. */
function unsupported(error: ProtoError): boolean {
  return clientSource(error)?.kind === "memoryUnsupported";
}

/** The daemon refused it: Labs → Memory is off. */
export function isMemoryOff(error: ProtoError): boolean {
  return error.code === "unsupported" && clientSource(error) === null;
}

export function expectBody<T extends ResponseBody["type"]>(
  body: ResponseBody,
  type: T,
): Extract<ResponseBody, { type: T }> {
  if (body.type !== type) {
    // i18n-ignore-next-line: an internal check that only fails on a daemon bug
    throw new Error(`expected ${type}, got ${body.type}`);
  }
  return body as Extract<ResponseBody, { type: T }>;
}

export function setPending(key: string, value: boolean): void {
  const pending = { ...state.pending };
  if (value) pending[key] = true;
  else delete pending[key];
  patchMemory({ pending });
}

/** Puts a changed memory everywhere it is shown. */
export function remember(memory: Memory, patch = patchMemory): void {
  const missing = { ...state.missing };
  delete missing[memory.id];
  patch({
    items: { ...state.items, [memory.id]: memory },
    memories: state.memories.map((entry) => (entry.id === memory.id ? memory : entry)),
    missing,
  });
}

export function forget(id: string, patch = patchMemory): void {
  const items = { ...state.items };
  delete items[id];
  patch({
    items,
    memories: state.memories.filter((entry) => entry.id !== id),
    missing: { ...state.missing, [id]: true },
  });
}

// ----- settings ----------------------------------------------------------------

export async function loadMemorySettings(): Promise<void> {
  const patchMemory = patchHere();
  patchMemory({ settingsLoading: true, settingsError: null });
  try {
    const body = expectBody(await send({ type: "get_settings" }), "memory_settings");
    patchMemory({ supported: true, settings: body.settings, settingsLoading: false });
  } catch (error) {
    const proto = toProtoError(error);
    if (unsupported(proto)) {
      patchMemory({ supported: false, settings: null, settingsLoading: false });
      return;
    }
    patchMemory({ settingsError: proto, settingsLoading: false });
  }
}

// ----- the list ------------------------------------------------------------------

export function currentFilter(): MemoryFilter {
  const statuses =
    state.view === "suggested"
      ? (["suggested"] as const)
      : state.view === "archived"
        ? (["archived", "superseded"] as const)
        : (["active"] as const);
  return {
    scopes: state.filter.scopes,
    project_key: null,
    kinds: state.filter.kinds,
    authors: state.filter.authors,
    out_of_date: state.filter.outOfDate,
    statuses: [...statuses],
    needs_review: state.view === "review",
    source_thread_id: null,
  };
}

let listToken = 0;

/** Which read of the list is the latest: a page of an older one is dropped. */
export function latestListRead(): number {
  return listToken;
}

/** Reads the first page for the current view, query and filters. */
export async function loadMemories(): Promise<void> {
  const token = ++listToken;
  patchMemory({ listLoading: true, listError: null });
  try {
    const query = state.query.trim();
    const body = expectBody(
      await send(
        query
          ? { type: "search", query, filter: currentFilter(), limit: 100 }
          : { type: "list", filter: currentFilter(), cursor: null, limit: 50 },
      ),
      "memory_page",
    );
    if (token !== listToken) return;
    patchMemory({
      memories: body.page.memories,
      nextCursor: body.page.next_cursor,
      suggestedCount: body.page.suggested_count,
      needsReviewCount: body.page.needs_review_count,
      listLoading: false,
      listLoaded: true,
    });
  } catch (error) {
    if (token !== listToken) return;
    const proto = toProtoError(error);
    if (isMemoryOff(proto) && state.settings) {
      patchMemory({
        settings: { ...state.settings, settings: { ...state.settings.settings, enabled: false } },
      });
    }
    patchMemory({ listError: proto, listLoading: false, listLoaded: true });
  }
}

// ----- one memory ------------------------------------------------------------------

export async function loadMemory(id: MemoryId): Promise<void> {
  const patch = patchHere();
  try {
    const body = expectBody(await send({ type: "get", id }), "memory_item");
    remember(body.memory, patch);
  } catch (error) {
    const proto = toProtoError(error);
    if (proto.code === "not_found") forget(id, patch);
    else throw proto;
  }
}

// ----- threads ---------------------------------------------------------------------

export async function loadThreadMemory(threadId: string): Promise<void> {
  const patchMemory = patchHere();
  try {
    const body = expectBody(await send({ type: "thread", thread_id: threadId }), "memory_thread");
    const threadErrors = { ...state.threadErrors };
    delete threadErrors[threadId];
    patchMemory({ threads: { ...state.threads, [threadId]: body.thread }, threadErrors });
  } catch (error) {
    patchMemory({ threadErrors: { ...state.threadErrors, [threadId]: toProtoError(error) } });
  }
}

// ----- events ------------------------------------------------------------------------

let refreshTimer: ReturnType<typeof setTimeout> | null = null;

/** Applies one daemon event; exported so tests need no socket. */
export function applyMemoryEvent(event: Event): void {
  if (event.type !== "memory_changed") return;
  if (event.reason === "settings") {
    void loadMemorySettings();
  }
  if (event.thread_id && state.threads[event.thread_id]) {
    void loadThreadMemory(event.thread_id);
  } else if (event.reason !== "injected") {
    // A change made elsewhere can move a memory into or out of any thread's
    // "saved by this thread" list.
    for (const threadId of Object.keys(state.threads)) void loadThreadMemory(threadId);
  }
  if (event.reason === "injected") return;
  for (const id of event.ids) {
    if (state.items[id]) {
      if (event.reason === "deleted") forget(id);
      else void loadMemory(id).catch(() => undefined);
    }
  }
  if (!state.listLoaded) return;
  // Several changes in a row refresh the list once.
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => {
    refreshTimer = null;
    void loadMemories();
  }, 120);
}

let unsubscribe: (() => void) | null = null;
let unsubscribeReady: (() => void) | null = null;
let unsubscribeClient: (() => void) | null = null;

function attach(client: ReturnType<typeof getClient>): void {
  unsubscribe?.();
  unsubscribeReady?.();
  unsubscribe = client.onEvent(({ event }) => applyMemoryEvent(event));
  unsubscribeReady = client.onReady(() => {
    void loadMemorySettings();
  });
}

/**
 * Follows memory events and re-reads the settings after every handshake,
 * following the client across a host switch or sign-in.
 */
export function ensureMemoryEvents(): void {
  if (unsubscribe) return;
  attach(getClient());
  unsubscribeClient = onClientChange((client) => {
    // A new daemon may not speak memory; its first handshake says. What was typed to
    // search and filter by stays; everything a computer said goes.
    computers += 1;
    listToken += 1;
    patchMemory({ ...initialState, view: state.view, query: state.query, filter: state.filter });
    attach(client);
  });
  if (getState().connection.status === "online") void loadMemorySettings();
}

export function stopMemoryEvents(): void {
  unsubscribe?.();
  unsubscribe = null;
  unsubscribeReady?.();
  unsubscribeReady = null;
  unsubscribeClient?.();
  unsubscribeClient = null;
}

/** Sends one memory request through a given computer's client. */
export async function sendMemoryTo(
  client: ReinClient,
  request: MemoryRequest,
): Promise<ResponseBody> {
  if (requester) return requester(request);
  return (await client.request({ type: "memory", request })) as ResponseBody;
}
