/**
 * What the memory pages and the thread's memory panel ask for and change.
 * The state they change is in store.ts, which the sidebar reads at startup.
 */
import type { ScopedResource } from "@/features/settingsScope/resource";
import type {
  Memory,
  MemoryDeleteScope,
  MemoryDeliveryThread,
  MemoryDraft,
  MemoryExport,
  MemoryId,
  MemoryPatch,
  MemoryProject,
  MemoryProjectAction,
  MemoryProjectOutcome,
  MemoryRequest,
  MemoryReviewDecision,
  MemorySettings,
  MemorySettingsUpdate,
  MemoryStartedFresh,
  ProtoError,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";
import {
  currentFilter,
  expectBody,
  forget,
  getMemoryState,
  latestListRead,
  loadMemories,
  loadMemory,
  loadMemorySettings,
  type MemoryState,
  type MemoryView,
  patchHere,
  patchMemory,
  remember,
  sendMemoryRequest,
  sendMemoryTo,
  setPending,
} from "./store";

/** Saves a settings change. Returns the error, if any, for the caller to show. */
export async function saveMemorySettings(update: MemorySettingsUpdate): Promise<ProtoError | null> {
  const patchMemory = patchHere();
  setPending("settings", true);
  try {
    const body = expectBody(
      await sendMemoryRequest({ type: "set_settings", update }),
      "memory_settings",
    );
    patchMemory({ settings: body.settings, settingsError: null });
    return null;
  } catch (error) {
    const proto = toProtoError(error);
    patchMemory({ settingsError: proto });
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
  const patchMemory = patchHere();
  setPending(`project:${key}`, true);
  try {
    const body = expectBody(
      await sendMemoryRequest({ type: "set_project_excluded", key, excluded }),
      "memory_settings",
    );
    patchMemory({ settings: body.settings, settingsError: null });
  } catch (error) {
    patchMemory({ settingsError: toProtoError(error) });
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
  const patchMemory = patchHere();
  setPending("project-identity", true);
  try {
    const body = expectBody(await sendMemoryRequest({ type: "project", action }), "memory_project");
    patchMemory({ settings: body.outcome.settings, settingsError: null });
    if (getMemoryState().listLoaded) void loadMemories();
    return body.outcome;
  } finally {
    setPending("project-identity", false);
  }
}

/**
 * Every note of one project that can be moved, for "Move notes…": read page by
 * page to the end, so the dialog lists all of them and "all" means what it
 * shows. The list reads a project with its aliases; only its own notes move.
 * All pages come from one computer, and none is asked for after `stopped`.
 */
export async function loadProjectNotes(
  key: string,
  stopped: () => boolean = () => false,
  client: ReinClient = getClient(),
): Promise<Memory[]> {
  const notes: Memory[] = [];
  let cursor: string | null = null;
  do {
    const body: Extract<ResponseBody, { type: "memory_page" }> = expectBody(
      await sendMemoryTo(client, {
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
  } while (cursor && !stopped());
  return notes;
}

export async function loadMemoryStats(): Promise<void> {
  const patchMemory = patchHere();
  try {
    const body = expectBody(await sendMemoryRequest({ type: "stats" }), "memory_stats");
    patchMemory({ stats: body.stats, statsError: null });
  } catch (error) {
    patchMemory({ statsError: toProtoError(error) });
  }
}

/** Everything in the store, for a download. */
export async function exportMemory(): Promise<MemoryExport> {
  const body = expectBody(await sendMemoryRequest({ type: "export" }), "memory_export");
  return body.export;
}

export async function deleteAllMemory(scope: MemoryDeleteScope): Promise<number> {
  const patchMemory = patchHere();
  setPending("delete-all", true);
  try {
    const body = expectBody(
      await sendMemoryRequest({ type: "delete_all", scope }),
      "memory_deleted",
    );
    patchMemory({ items: {}, revisions: {}, memories: [], nextCursor: null });
    void loadMemoryStats();
    void loadMemorySettings();
    if (getMemoryState().listLoaded) void loadMemories();
    return body.count;
  } finally {
    setPending("delete-all", false);
  }
}

export async function loadMoreMemories(): Promise<void> {
  const patchMemory = patchHere();
  const cursor = getMemoryState().nextCursor;
  if (!cursor || getMemoryState().moreLoading) return;
  const token = latestListRead();
  patchMemory({ moreLoading: true });
  try {
    const body = expectBody(
      await sendMemoryRequest({ type: "list", filter: currentFilter(), cursor, limit: 50 }),
      "memory_page",
    );
    if (token !== latestListRead()) return;
    patchMemory({
      memories: [...getMemoryState().memories, ...body.page.memories],
      nextCursor: body.page.next_cursor,
      moreLoading: false,
    });
  } catch (error) {
    if (token !== latestListRead()) return;
    patchMemory({ listError: toProtoError(error), moreLoading: false });
  }
}

export function setMemoryView(view: MemoryView): void {
  if (view === getMemoryState().view) return;
  patchMemory({ view, memories: [], nextCursor: null, listLoaded: false });
  void loadMemories();
}

let queryTimer: ReturnType<typeof setTimeout> | null = null;

/** Updates the search text and reloads after a short pause. */
export function setMemoryQuery(query: string): void {
  patchMemory({ query });
  if (queryTimer) clearTimeout(queryTimer);
  queryTimer = setTimeout(() => {
    queryTimer = null;
    void loadMemories();
  }, 180);
}

export function setMemoryFilter(filter: Partial<MemoryState["filter"]>): void {
  patchMemory({ filter: { ...getMemoryState().filter, ...filter } });
  void loadMemories();
}

export async function loadRevisions(id: MemoryId): Promise<void> {
  const patchMemory = patchHere();
  try {
    const body = expectBody(await sendMemoryRequest({ type: "revisions", id }), "memory_revisions");
    patchMemory({ revisions: { ...getMemoryState().revisions, [id]: body.revisions } });
  } catch {
    // The detail still shows the memory; its history simply stays closed.
  }
}

async function change(id: string, kind: string, request: MemoryRequest): Promise<Memory | null> {
  const patch = patchHere();
  setPending(`${id}:${kind}`, true);
  try {
    const body = await sendMemoryRequest(request);
    if (body.type === "memory_item") {
      remember(body.memory, patch);
      void loadRevisions(body.memory.id);
      return body.memory;
    }
    return null;
  } finally {
    setPending(`${id}:${kind}`, false);
  }
}

export async function createMemory(draft: MemoryDraft): Promise<Memory> {
  const patch = patchHere();
  setPending("create", true);
  try {
    const body = expectBody(await sendMemoryRequest({ type: "create", draft }), "memory_item");
    remember(body.memory, patch);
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
  const patch = patchHere();
  setPending(`${id}:delete`, true);
  try {
    await sendMemoryRequest({ type: "delete", id });
    forget(id, patch);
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
  if (getMemoryState().listLoaded) void loadMemories();
}

/** Accepts, rejects or edits a suggestion. Returns the memory it became, if any. */
export async function reviewMemory(
  id: MemoryId,
  decision: MemoryReviewDecision,
): Promise<Memory | null> {
  const patch = patchHere();
  setPending(`${id}:review`, true);
  try {
    const body = await sendMemoryRequest({ type: "review", id, decision });
    if (body.type === "memory_item") {
      remember(body.memory, patch);
      if (body.memory.id !== id) forget(id, patch);
    } else {
      forget(id, patch);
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
  return expectBody(await sendMemoryRequest({ type: "deliveries", id }), "memory_deliveries")
    .deliveries.threads;
}

/**
 * Start them fresh: each idle thread's next turn starts a new conversation,
 * handed the history, so a note's old text leaves it.
 */
export async function startThreadsFresh(threadIds: string[]): Promise<MemoryStartedFresh> {
  return expectBody(
    await sendMemoryRequest({ type: "start_fresh", thread_ids: threadIds }),
    "memory_started_fresh",
  ).result;
}

/** The person says a note a thread was shown did not fit it (local feedback). */
export async function markNotRelevant(id: MemoryId, threadId: string): Promise<void> {
  expectBody(
    await sendMemoryRequest({ type: "not_relevant", id, thread_id: threadId }),
    "memory_feedback",
  );
}

export async function setThreadMemoryDisabled(threadId: string, disabled: boolean): Promise<void> {
  const patchMemory = patchHere();
  setPending(`thread:${threadId}`, true);
  try {
    const body = expectBody(
      await sendMemoryRequest({ type: "set_thread_disabled", thread_id: threadId, disabled }),
      "memory_thread",
    );
    patchMemory({ threads: { ...getMemoryState().threads, [threadId]: body.thread } });
  } catch (error) {
    patchMemory({
      threadErrors: { ...getMemoryState().threadErrors, [threadId]: toProtoError(error) },
    });
  } finally {
    setPending(`thread:${threadId}`, false);
  }
}

/** A computer's memory settings with the projects they apply to (ADR-159). */
export type ScopedMemorySettings = MemorySettings & {
  editable: boolean;
  projects: MemoryProject[];
};

function memoryView(body: ResponseBody): ScopedMemorySettings {
  const view = expectBody(body, "memory_settings").settings;
  return { ...view.settings, editable: view.editable, projects: view.projects };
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
