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
import type { ScopedResource } from "@/features/settingsScope/resource";
import type {
  Event,
  Memory,
  MemoryAuthor,
  MemoryDeleteScope,
  MemoryDeliveryThread,
  MemoryDraft,
  MemoryExport,
  MemoryFilter,
  MemoryId,
  MemoryKind,
  MemoryPatch,
  MemoryProject,
  MemoryProjectAction,
  MemoryProjectOutcome,
  MemoryRequest,
  MemoryReviewDecision,
  MemoryRevision,
  MemoryScopeKind,
  MemorySettings,
  MemorySettingsUpdate,
  MemorySettingsView,
  MemoryStartedFresh,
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

function set(patch: Partial<MemoryState>): void {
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

function expect<T extends ResponseBody["type"]>(
  body: ResponseBody,
  type: T,
): Extract<ResponseBody, { type: T }> {
  if (body.type !== type) {
    // i18n-ignore-next-line: an internal check that only fails on a daemon bug
    throw new Error(`expected ${type}, got ${body.type}`);
  }
  return body as Extract<ResponseBody, { type: T }>;
}

function setPending(key: string, value: boolean): void {
  const pending = { ...state.pending };
  if (value) pending[key] = true;
  else delete pending[key];
  set({ pending });
}

/** Puts a changed memory everywhere it is shown. */
function remember(memory: Memory): void {
  const missing = { ...state.missing };
  delete missing[memory.id];
  set({
    items: { ...state.items, [memory.id]: memory },
    memories: state.memories.map((entry) => (entry.id === memory.id ? memory : entry)),
    missing,
  });
}

function forget(id: string): void {
  const items = { ...state.items };
  delete items[id];
  set({
    items,
    memories: state.memories.filter((entry) => entry.id !== id),
    missing: { ...state.missing, [id]: true },
  });
}

// ----- settings ----------------------------------------------------------------

export async function loadMemorySettings(): Promise<void> {
  set({ settingsLoading: true, settingsError: null });
  try {
    const body = expect(await send({ type: "get_settings" }), "memory_settings");
    set({ supported: true, settings: body.settings, settingsLoading: false });
  } catch (error) {
    const proto = toProtoError(error);
    if (unsupported(proto)) {
      set({ supported: false, settings: null, settingsLoading: false });
      return;
    }
    set({ settingsError: proto, settingsLoading: false });
  }
}

/** Saves a settings change. Returns the error, if any, for the caller to show. */
export async function saveMemorySettings(update: MemorySettingsUpdate): Promise<ProtoError | null> {
  setPending("settings", true);
  try {
    const body = expect(await send({ type: "set_settings", update }), "memory_settings");
    set({ settings: body.settings, settingsError: null });
    return null;
  } catch (error) {
    const proto = toProtoError(error);
    set({ settingsError: proto });
    return proto;
  } finally {
    setPending("settings", false);
  }
}

export async function setMemoryEnabled(enabled: boolean): Promise<void> {
  await saveMemorySettings({ enabled });
  if (enabled) void loadMemories();
}

export async function setProjectExcluded(key: string, excluded: boolean): Promise<void> {
  setPending(`project:${key}`, true);
  try {
    const body = expect(
      await send({ type: "set_project_excluded", key, excluded }),
      "memory_settings",
    );
    set({ settings: body.settings, settingsError: null });
  } catch (error) {
    set({ settingsError: toProtoError(error) });
  } finally {
    setPending(`project:${key}`, false);
  }
}

/**
 * A project identity action (ADR-247): link, merge, split a fork, move notes,
 * dismiss a suggestion. Throws the daemon's refusal for the caller to show.
 */
export async function applyProjectAction(
  action: MemoryProjectAction,
): Promise<MemoryProjectOutcome> {
  setPending("project-identity", true);
  try {
    const body = expect(await send({ type: "project", action }), "memory_project");
    set({ settings: body.outcome.settings, settingsError: null });
    if (state.listLoaded) void loadMemories();
    return body.outcome;
  } finally {
    setPending("project-identity", false);
  }
}

/**
 * Every note of one project that can be moved, for "Move notes…": read page by
 * page to the end, so the dialog lists all of them and "all" means what it
 * shows. The list reads a project with its aliases; only its own notes move.
 */
export async function loadProjectNotes(key: string): Promise<Memory[]> {
  const notes: Memory[] = [];
  let cursor: string | null = null;
  do {
    const body: Extract<ResponseBody, { type: "memory_page" }> = expect(
      await send({
        type: "list",
        filter: {
          scopes: [],
          project_key: key,
          kinds: [],
          authors: [],
          out_of_date: false,
          statuses: ["active", "suggested", "archived"],
          needs_review: false,
          source_thread_id: null,
        },
        cursor,
        limit: 100,
      }),
      "memory_page",
    );
    notes.push(...body.page.memories.filter((memory) => memory.scope.id === key));
    cursor = body.page.next_cursor;
  } while (cursor);
  return notes;
}

export async function loadMemoryStats(): Promise<void> {
  try {
    const body = expect(await send({ type: "stats" }), "memory_stats");
    set({ stats: body.stats, statsError: null });
  } catch (error) {
    set({ statsError: toProtoError(error) });
  }
}

/** Everything in the store, for a download. */
export async function exportMemory(): Promise<MemoryExport> {
  const body = expect(await send({ type: "export" }), "memory_export");
  return body.export;
}

export async function deleteAllMemory(scope: MemoryDeleteScope): Promise<number> {
  setPending("delete-all", true);
  try {
    const body = expect(await send({ type: "delete_all", scope }), "memory_deleted");
    set({ items: {}, revisions: {}, memories: [], nextCursor: null });
    void loadMemoryStats();
    void loadMemorySettings();
    if (state.listLoaded) void loadMemories();
    return body.count;
  } finally {
    setPending("delete-all", false);
  }
}

// ----- the list ------------------------------------------------------------------

function currentFilter(): MemoryFilter {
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

/** Reads the first page for the current view, query and filters. */
export async function loadMemories(): Promise<void> {
  const token = ++listToken;
  set({ listLoading: true, listError: null });
  try {
    const query = state.query.trim();
    const body = expect(
      await send(
        query
          ? { type: "search", query, filter: currentFilter(), limit: 100 }
          : { type: "list", filter: currentFilter(), cursor: null, limit: 50 },
      ),
      "memory_page",
    );
    if (token !== listToken) return;
    set({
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
      set({
        settings: { ...state.settings, settings: { ...state.settings.settings, enabled: false } },
      });
    }
    set({ listError: proto, listLoading: false, listLoaded: true });
  }
}

export async function loadMoreMemories(): Promise<void> {
  const cursor = state.nextCursor;
  if (!cursor || state.moreLoading) return;
  const token = listToken;
  set({ moreLoading: true });
  try {
    const body = expect(
      await send({ type: "list", filter: currentFilter(), cursor, limit: 50 }),
      "memory_page",
    );
    if (token !== listToken) return;
    set({
      memories: [...state.memories, ...body.page.memories],
      nextCursor: body.page.next_cursor,
      moreLoading: false,
    });
  } catch (error) {
    if (token !== listToken) return;
    set({ listError: toProtoError(error), moreLoading: false });
  }
}

export function setMemoryView(view: MemoryView): void {
  if (view === state.view) return;
  set({ view, memories: [], nextCursor: null, listLoaded: false });
  void loadMemories();
}

let queryTimer: ReturnType<typeof setTimeout> | null = null;

/** Updates the search text and reloads after a short pause. */
export function setMemoryQuery(query: string): void {
  set({ query });
  if (queryTimer) clearTimeout(queryTimer);
  queryTimer = setTimeout(() => {
    queryTimer = null;
    void loadMemories();
  }, 180);
}

export function setMemoryFilter(filter: Partial<MemoryState["filter"]>): void {
  set({ filter: { ...state.filter, ...filter } });
  void loadMemories();
}

// ----- one memory ------------------------------------------------------------------

export async function loadMemory(id: MemoryId): Promise<void> {
  try {
    const body = expect(await send({ type: "get", id }), "memory_item");
    remember(body.memory);
  } catch (error) {
    const proto = toProtoError(error);
    if (proto.code === "not_found") forget(id);
    else throw proto;
  }
}

export async function loadRevisions(id: MemoryId): Promise<void> {
  try {
    const body = expect(await send({ type: "revisions", id }), "memory_revisions");
    set({ revisions: { ...state.revisions, [id]: body.revisions } });
  } catch {
    // The detail still shows the memory; its history simply stays closed.
  }
}

async function change(id: string, kind: string, request: MemoryRequest): Promise<Memory | null> {
  setPending(`${id}:${kind}`, true);
  try {
    const body = await send(request);
    if (body.type === "memory_item") {
      remember(body.memory);
      void loadRevisions(body.memory.id);
      return body.memory;
    }
    return null;
  } finally {
    setPending(`${id}:${kind}`, false);
  }
}

export async function createMemory(draft: MemoryDraft): Promise<Memory> {
  setPending("create", true);
  try {
    const body = expect(await send({ type: "create", draft }), "memory_item");
    remember(body.memory);
    void loadMemories();
    return body.memory;
  } finally {
    setPending("create", false);
  }
}

export async function updateMemory(
  id: MemoryId,
  patch: MemoryPatch,
  expectedRevision: number | null,
): Promise<Memory | null> {
  return change(id, "update", {
    type: "update",
    id,
    patch,
    expected_revision: expectedRevision,
  });
}

export async function setMemoryPinned(id: MemoryId, pinned: boolean): Promise<void> {
  await change(id, "pin", { type: "set_pinned", id, pinned });
  void loadMemories();
}

export async function setMemoryArchived(id: MemoryId, archived: boolean): Promise<void> {
  await change(id, "archive", archived ? { type: "archive", id } : { type: "restore", id });
  void loadMemories();
}

export async function deleteMemory(id: MemoryId): Promise<void> {
  setPending(`${id}:delete`, true);
  try {
    await send({ type: "delete", id });
    forget(id);
    void loadMemories();
  } finally {
    setPending(`${id}:delete`, false);
  }
}

/** Stands behind an agent's note: it may be core memory, and agents ask before changing it. */
export async function acceptMemory(id: MemoryId): Promise<void> {
  await change(id, "accept", { type: "accept", id });
  void loadMemories();
}

/** "Keep this one" on a conflict pair: the other side is replaced by it. */
export async function keepConflictSide(keep: MemoryId, other: MemoryId): Promise<Memory | null> {
  const kept = await change(keep, "keep", { type: "resolve_conflict", keep });
  void loadMemory(other).catch(() => undefined);
  void loadMemories();
  return kept;
}

/** Undo of an agent's save from the thread: archives the note. */
export async function undoMemorySave(id: MemoryId): Promise<void> {
  await change(id, "archive", { type: "archive", id });
  if (state.listLoaded) void loadMemories();
}

/** Accepts, rejects or edits a suggestion. Returns the memory it became, if any. */
export async function reviewMemory(
  id: MemoryId,
  decision: MemoryReviewDecision,
): Promise<Memory | null> {
  setPending(`${id}:review`, true);
  try {
    const body = await send({ type: "review", id, decision });
    if (body.type === "memory_item") {
      remember(body.memory);
      if (body.memory.id !== id) forget(id);
    } else {
      forget(id);
    }
    void loadMemories();
    return body.type === "memory_item" ? body.memory : null;
  } finally {
    setPending(`${id}:review`, false);
  }
}

// ----- delivery (ADR-243) -----------------------------------------------------------

/** The live threads whose conversation was shown a memory, newest first. */
export async function loadDeliveries(id: MemoryId): Promise<MemoryDeliveryThread[]> {
  return expect(await send({ type: "deliveries", id }), "memory_deliveries").deliveries.threads;
}

/**
 * Start them fresh: each idle thread's next turn starts a new conversation,
 * handed the history, so a note's old text leaves it.
 */
export async function startThreadsFresh(threadIds: string[]): Promise<MemoryStartedFresh> {
  return expect(await send({ type: "start_fresh", thread_ids: threadIds }), "memory_started_fresh")
    .result;
}

/** The person says a note a thread was shown did not fit it (local feedback). */
export async function markNotRelevant(id: MemoryId, threadId: string): Promise<void> {
  expect(await send({ type: "not_relevant", id, thread_id: threadId }), "memory_feedback");
}

// ----- threads ---------------------------------------------------------------------

export async function loadThreadMemory(threadId: string): Promise<void> {
  try {
    const body = expect(await send({ type: "thread", thread_id: threadId }), "memory_thread");
    const threadErrors = { ...state.threadErrors };
    delete threadErrors[threadId];
    set({ threads: { ...state.threads, [threadId]: body.thread }, threadErrors });
  } catch (error) {
    set({ threadErrors: { ...state.threadErrors, [threadId]: toProtoError(error) } });
  }
}

export async function setThreadMemoryDisabled(threadId: string, disabled: boolean): Promise<void> {
  setPending(`thread:${threadId}`, true);
  try {
    const body = expect(
      await send({ type: "set_thread_disabled", thread_id: threadId, disabled }),
      "memory_thread",
    );
    set({ threads: { ...state.threads, [threadId]: body.thread } });
  } catch (error) {
    set({ threadErrors: { ...state.threadErrors, [threadId]: toProtoError(error) } });
  } finally {
    setPending(`thread:${threadId}`, false);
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
    // A new daemon may not speak memory; its first handshake says.
    set({ supported: null, settings: null, threads: {}, items: {}, listLoaded: false });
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

/** A computer's memory settings with the projects they apply to (ADR-159). */
export type ScopedMemorySettings = MemorySettings & {
  editable: boolean;
  projects: MemoryProject[];
};

function memoryView(body: ResponseBody): ScopedMemorySettings {
  const view = expect(body, "memory_settings").settings;
  return { ...view.settings, editable: view.editable, projects: view.projects };
}

/** Sends one memory request through a given computer's client. */
export async function sendMemoryTo(
  client: ReinClient,
  request: MemoryRequest,
): Promise<ResponseBody> {
  if (requester) return requester(request);
  return (await client.request({ type: "memory", request })) as ResponseBody;
}

/**
 * Memory settings as Settings edits them: together on every computer in
 * scope. The projects and storage are each computer's own.
 */
export const memorySettingsResource: ScopedResource<ScopedMemorySettings> = {
  id: "memory-settings",
  // Sends only the changed fields: no fresh read needed first.
  partial: true,
  supported: () => true,
  read: async (client) => memoryView(await sendMemoryTo(client, { type: "get_settings" })),
  write: async (client, _next, patch) => {
    const { editable: _editable, projects: _projects, ...update } = patch;
    return memoryView(await sendMemoryTo(client, { type: "set_settings", update }));
  },
};
