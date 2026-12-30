/**
 * What a thread action already shows while its computer applies it (ADR-296),
 * after T3 Code's optimistic thread updates.
 *
 * The store's `threads` hold only what the daemon said. A patch lies over one
 * summary and names just the fields its action changes, so whatever else the
 * daemon says about the thread meanwhile still shows. It goes when the
 * summary shows the change, when the summary says something else about one of
 * those fields (the newer word wins), or when the action is refused.
 *
 * This module is pure; the store lays, answers and times the patches.
 */
import type { ThreadId, ThreadSummary } from "@/gen";
import { settleRefused } from "@/lib/threadMenu";

/** Summary fields by name; an `undefined` value means the field is absent. */
type Fields = Partial<Record<keyof ThreadSummary, unknown>>;

export type ThreadPatch = {
  /** The action it belongs to; one action may patch several threads. */
  readonly id: number;
  /** What the action changes, as it will read. */
  readonly fields: Fields;
  /** The daemon's values the patch was laid over, plus any it only watches. */
  readonly base: Fields;
  /** What the thread asked of the person when the patch was laid. */
  readonly hand?: Hand;
  /** The action was answered; the summary that shows it may still be on its way. */
  readonly done: boolean;
  /** A drag or move: the list takes no other until it is answered. */
  readonly drop?: true;
};

/** The fields by which a thread asks for the person. */
type Hand = Pick<ThreadSummary, "agent_state" | "needs_attention" | "pending_guest_requests">;

export function handOf(live: ThreadSummary): Hand {
  return {
    agent_state: live.agent_state,
    needs_attention: live.needs_attention,
    pending_guest_requests: live.pending_guest_requests,
  };
}

/** Whether the thread asks for the person in a way it did not when `then` was read. */
function handRaised(live: ThreadSummary, then: Hand): boolean {
  const asks = live.agent_state === "awaiting_approval" || live.agent_state === "error";
  return (
    (asks && live.agent_state !== then.agent_state) ||
    (live.needs_attention && !then.needs_attention) ||
    (live.pending_guest_requests ?? 0) > (then.pending_guest_requests ?? 0)
  );
}

/** One computer's patches, by its own thread ids, oldest first. */
export type PendingPatches = Record<ThreadId, readonly ThreadPatch[]>;

/** Times the daemon stamps itself: only whether there is one can be compared. */
const STAMPS: ReadonlySet<string> = new Set([
  "pinned_at",
  "settled_at",
  "unsettled_at",
  "snoozed_at",
  "archived_at",
]);
/** Times the person picks, which the daemon may write another way. */
const TIMES: ReadonlySet<string> = new Set(["snoozed_until", "snooze_until"]);

function same(left: unknown, right: unknown): boolean {
  const a = left ?? null;
  const b = right ?? null;
  if (a === b) return true;
  // Only a group is an object, and every list read makes a new one.
  return (
    typeof a === "object" &&
    typeof b === "object" &&
    a !== null &&
    b !== null &&
    JSON.stringify(a) === JSON.stringify(b)
  );
}

/** Whether the daemon's value of a field says what the patch says. */
function fieldAgrees(field: string, live: unknown, wanted: unknown): boolean {
  if (STAMPS.has(field)) return (live == null) === (wanted == null);
  if (TIMES.has(field)) {
    if (live == null || wanted == null) return (live == null) === (wanted == null);
    return Date.parse(String(live)) === Date.parse(String(wanted));
  }
  if (field === "settled_override") return (live === "settled") === (wanted === "settled");
  if (field === "group") {
    const a = live as ThreadSummary["group"] | null;
    const b = wanted as ThreadSummary["group"] | null;
    return (a?.id ?? null) === (b?.id ?? null) && (a?.name ?? null) === (b?.name ?? null);
  }
  return same(live, wanted);
}

/** The fields in which `next` differs from `shown`. */
export function changedFields(shown: ThreadSummary, next: ThreadSummary): Fields {
  const fields: Fields = {};
  const keys = new Set([...Object.keys(shown), ...Object.keys(next)] as Array<keyof ThreadSummary>);
  for (const key of keys) if (!same(shown[key], next[key])) fields[key] = next[key];
  return fields;
}

/** `live`'s values of the fields `of` names. */
export function valuesOf(live: ThreadSummary, of: Fields): Fields {
  const values: Fields = {};
  for (const key of Object.keys(of) as Array<keyof ThreadSummary>) values[key] = live[key];
  return values;
}

function applied(live: ThreadSummary, patches: readonly ThreadPatch[]): ThreadSummary {
  const next: Record<string, unknown> = { ...live };
  for (const patch of patches) {
    for (const [field, value] of Object.entries(patch.fields)) {
      if (value === undefined) delete next[field];
      else next[field] = value;
    }
  }
  return next as ThreadSummary;
}

/**
 * The patches still needed over `live`, oldest first; the same array when
 * nothing changed. A patch over a field an earlier one still holds is not
 * judged yet: an Undo pressed before the settle it undoes was even seen
 * would read as already done.
 */
export function stillPending(
  live: ThreadSummary,
  patches: readonly ThreadPatch[],
): readonly ThreadPatch[] {
  const held = new Set<string>();
  const landed = new Set<string>();
  const kept: ThreadPatch[] = [];
  let changed = false;
  for (const patch of patches) {
    const fields = Object.entries(patch.fields);
    const hold = (entry: ThreadPatch) => {
      for (const [field] of fields) held.add(field);
      kept.push(entry);
    };
    // The thread came to life under it: an agent at work is never settled, and
    // nothing that newly needs the person may stay out of sight.
    const settles = patch.fields.settled_override === "settled" || patch.fields.archived_at != null;
    const hides = settles || patch.fields.snoozed_until != null;
    if (
      (settles && settleRefused(live)) ||
      (hides && patch.hand !== undefined && handRaised(live, patch.hand))
    ) {
      changed = true;
      continue;
    }
    if (fields.some(([field]) => held.has(field))) {
      hold(patch);
      continue;
    }
    const value = (field: string) => live[field as keyof ThreadSummary];
    if (fields.every(([field, wanted]) => fieldAgrees(field, value(field), wanted))) {
      for (const [field] of fields) landed.add(field);
      changed = true;
      continue;
    }
    // Moved to something the patch did not ask for, and not by an earlier
    // patch that just landed: another device or the daemon spoke last.
    const overruled = Object.entries(patch.base).some(
      ([field, before]) =>
        !landed.has(field) &&
        !same(value(field), before) &&
        !(field in patch.fields && fieldAgrees(field, value(field), fieldOf(patch, field))),
    );
    if (overruled) {
      changed = true;
      continue;
    }
    if (Object.keys(patch.base).some((field) => landed.has(field))) {
      changed = true;
      hold({ ...patch, base: { ...patch.base, ...valuesOf(live, patch.fields) } });
    } else {
      hold(patch);
    }
  }
  return changed ? kept : patches;
}

function fieldOf(patch: ThreadPatch, field: string): unknown {
  return patch.fields[field as keyof ThreadSummary];
}

// ---------------------------------------------------------------------------
// Reading the threads as they show
// ---------------------------------------------------------------------------

/** What the readers need of one computer's copy of the store. */
export type PatchedThreads = {
  threads: Record<ThreadId, ThreadSummary>;
  pendingPatches?: PendingPatches | undefined;
  connection?: { status: string } | undefined;
};

/** The patches that show: none once the computer is known to be out of reach. */
function showing(from: PatchedThreads): PendingPatches | null {
  const patches = from.pendingPatches;
  if (patches === undefined || from.connection?.status === "offline") return null;
  for (const _threadId in patches) return patches;
  return null;
}

/** A patched summary, kept while neither it nor its patches change, so its row is not redrawn. */
const copies = new WeakMap<
  ThreadSummary,
  { patches: readonly ThreadPatch[]; copy: ThreadSummary }
>();

function patched(live: ThreadSummary, patches: readonly ThreadPatch[] | undefined): ThreadSummary {
  if (!patches || patches.length === 0) return live;
  const known = copies.get(live);
  if (known?.patches === patches) return known.copy;
  const copy = applied(live, patches);
  copies.set(live, { patches, copy });
  return copy;
}

const maps = new WeakMap<
  Record<ThreadId, ThreadSummary>,
  { patches: PendingPatches; shown: Record<ThreadId, ThreadSummary> }
>();

/**
 * One computer's threads as they show, pending actions included. The map
 * itself while nothing is pending, and one kept copy while something is.
 */
export function shownThreads(from: PatchedThreads): Record<ThreadId, ThreadSummary> {
  const patches = showing(from);
  if (patches === null) return from.threads;
  const known = maps.get(from.threads);
  if (known?.patches === patches) return known.shown;
  const shown = { ...from.threads };
  for (const [threadId, own] of Object.entries(patches)) {
    const live = shown[threadId];
    if (live) shown[threadId] = patched(live, own);
  }
  maps.set(from.threads, { patches, shown });
  return shown;
}

/** One thread as it shows, by its computer's own id. */
export function shownThread(from: PatchedThreads, threadId: ThreadId): ThreadSummary | undefined {
  const live = from.threads[threadId];
  return live && patched(live, showing(from)?.[threadId]);
}
