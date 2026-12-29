/**
 * The thread list's sections (ADR-056), ported from T3 Code.
 *
 * Every thread is in exactly one section, in T3's precedence: Snoozed, then
 * Settled, then Pinned, then Working (only while the Working section is on),
 * then Active. The daemon stores settlement, pins, order keys and snoozes and
 * works out `working`, its 2-second exit grace and `returned_at`; this module
 * only sorts and partitions what the summaries say, so the TypeScript stays
 * view-only (ADR-001).
 *
 * The sort helpers are ports of T3's `threadSort.ts` (`sortSettledThreads`,
 * `sortPinnedThreadsByOrderKey`, `sortActiveThreadsByOrderKey`) and
 * `threadInbox.ts` (`sortInboxThreadsByReturn`, `sortWorkingThreadsBySend`).
 *
 * A daemon older than ADR-056 sends no stored placement. Its summaries carry
 * only the legacy `tab`, `pinned` and `snoozed_until`, so the section is
 * derived from those instead (`isLegacySummary`).
 */
import type { HarnessKind, HostId, ThreadSection, ThreadSummary } from "@/gen";
import { hostEnabled } from "@/lib/host-switch";
import type { Route } from "@/lib/router";
import type { AppState, ThreadFilterState, UiState } from "@/lib/store/appStore";
import { parseSearchQuery, threadMatches } from "@/lib/threadSearch";

/** The five sections, in the order the list shows them. */
export const SECTION_ORDER: readonly ThreadSection[] = [
  "pinned",
  "active",
  "working",
  "snoozed",
  "settled",
];

/** The sections that fold away, closed by default (T3's shelves). */
export type ShelfSection = "working" | "snoozed" | "settled";

/** Settled shows its newest threads first and more on request, as T3 pages it. */
export const SETTLED_TAIL_INITIAL = 10;
export const SETTLED_TAIL_PAGE = 25;

export function isSnoozed(thread: ThreadSummary, now: number): boolean {
  if (!thread.snoozed_until) return false;
  const until = Date.parse(thread.snoozed_until);
  return Number.isFinite(until) ? until > now : false;
}

/**
 * Whether the thread is raising a hand. An older daemon's `needs_attention`
 * also counts "Done and not yet settled", which opening the thread never
 * clears and which the row words as Done, so for those summaries only the
 * actionable fields count.
 */
export function needsAttention(thread: ThreadSummary, now: number): boolean {
  if (isSnoozed(thread, now)) return false;
  // A side chat has no row, so no count may point at it: its approval shows
  // in its parent's Side chat tab and alerts on its own (ADR-112).
  if (thread.side_chat_of != null) return false;
  if (isArchived(thread)) return false;
  const daemonSays = isLegacySummary(thread)
    ? (thread.pending_guest_requests ?? 0) > 0
    : thread.needs_attention;
  return (
    daemonSays ||
    thread.agent_state === "awaiting_approval" ||
    thread.agent_state === "error" ||
    (thread.agent_state === "rate_limited" && !thread.pinned)
  );
}

/**
 * Whether this summary came from a daemon older than ADR-056: those never
 * send `section`, so their placement lives only in the legacy `tab`.
 */
export function isLegacySummary(thread: Pick<ThreadSummary, "section">): boolean {
  return thread.section === undefined;
}

/**
 * Whether a turn finished since the person last opened the thread (T3's
 * unread). An older daemon records no visits: its `unread` means "in the
 * Done tab and not yet settled", which opening the thread never clears, so
 * the list does not claim it and words the row as Done, as before.
 */
export function isUnread(thread: Pick<ThreadSummary, "section" | "unread">): boolean {
  return !isLegacySummary(thread) && thread.unread;
}

/** The stored settlement says Settled (or, on an older daemon, the Settled tab). */
export function isSettled(
  thread: Pick<ThreadSummary, "section" | "tab" | "settled_override">,
): boolean {
  return isLegacySummary(thread) ? thread.tab === "settled" : thread.settled_override === "settled";
}

/**
 * The thread is archived (ADR-274): in no section and no count, only in
 * Settings → Threads and in search. A thread that is only settled is not.
 */
export function isArchived(thread: Pick<ThreadSummary, "archived_at">): boolean {
  return thread.archived_at != null;
}

/** The daemon's Working predicate, including its 2-second exit grace. */
export function isWorking(thread: Pick<ThreadSummary, "section" | "tab" | "working">): boolean {
  return isLegacySummary(thread) ? thread.tab === "working" : thread.working === true;
}

/**
 * The section a thread belongs in. `workingSection` off folds Working
 * threads into Active, as T3 does when its Working section is turned off.
 */
export function threadSection(
  thread: ThreadSummary,
  now: number,
  workingSection = true,
): ThreadSection {
  if (isSnoozed(thread, now)) return "snoozed";
  if (isSettled(thread)) return "settled";
  if (thread.pinned) return "pinned";
  if (workingSection && isWorking(thread)) return "working";
  return "active";
}

function ms(value: string | null | undefined): number | null {
  if (!value) return null;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

/**
 * Keeps what `read` works out from a summary. A summary is replaced, never
 * changed, so one thread's news parses the dates of that thread alone while
 * the list around it is sorted again.
 */
function perSummary(read: (thread: ThreadSummary) => number): (thread: ThreadSummary) => number {
  const known = new WeakMap<ThreadSummary, number>();
  return (thread) => {
    let value = known.get(thread);
    if (value === undefined) {
      value = read(thread);
      known.set(thread, value);
    }
    return value;
  };
}

/** When the thread was created; an older daemon's summary falls back to its last activity. */
const createdMs = perSummary((thread) => ms(thread.created_at) ?? ms(thread.last_activity) ?? 0);

function byId(left: ThreadSummary, right: ThreadSummary): number {
  return left.thread_id < right.thread_id ? -1 : left.thread_id > right.thread_id ? 1 : 0;
}

/** `at` is read for every comparison, so it is one of the kept stamps (`perSummary`). */
function newestFirst(threads: readonly ThreadSummary[], at: (thread: ThreadSummary) => number) {
  return [...threads].sort((left, right) => at(right) - at(left) || byId(left, right));
}

/**
 * Pinned: threads with an order key first, by key; then threads without one,
 * newest first. A new pin is given a key at the top of the run.
 */
export function sortPinnedByOrderKey(threads: readonly ThreadSummary[]): ThreadSummary[] {
  const keyed = threads.filter((thread) => thread.pin_order_key != null);
  const keyless = threads.filter((thread) => thread.pin_order_key == null);
  keyed.sort((left, right) => {
    const a = left.pin_order_key ?? "";
    const b = right.pin_order_key ?? "";
    return a < b ? -1 : a > b ? 1 : byId(left, right);
  });
  return [...keyed, ...newestFirst(keyless, createdMs)];
}

const activeAnchorMs = perSummary((thread) =>
  Math.max(createdMs(thread), ms(thread.unsettled_at) ?? 0),
);

/**
 * Active with the Working section off: threads without an order key come
 * first, newest of created or un-settled first, so new and un-settled
 * threads land on top. Threads with a key follow, by key.
 */
export function sortActiveByOrderKey(threads: readonly ThreadSummary[]): ThreadSummary[] {
  return [...threads].sort((left, right) => {
    const a = left.active_order_key;
    const b = right.active_order_key;
    if (a == null && b != null) return -1;
    if (a != null && b == null) return 1;
    let order = 0;
    if (a != null && b != null) order = a < b ? -1 : a > b ? 1 : 0;
    else order = activeAnchorMs(right) - activeAnchorMs(left);
    return order || byId(left, right);
  });
}

const returnedMs = perSummary((thread) =>
  Math.max(
    createdMs(thread),
    ms(thread.unsettled_at) ?? 0,
    ms(thread.last_turn_requested_at) ?? 0,
    ms(thread.last_turn_completed_at) ?? 0,
    ms(thread.returned_at) ?? 0,
  ),
);

/**
 * Active with the Working section on: by when each thread came back to the
 * person, the latest of creation, un-settling, the last turn's request and
 * completion, and the moment it stopped working.
 */
export function sortInboxByReturn(threads: readonly ThreadSummary[]): ThreadSummary[] {
  return newestFirst(threads, returnedMs);
}

const sentMs = perSummary((thread) =>
  Math.max(
    createdMs(thread),
    ms(thread.last_user_message_at ?? thread.last_turn_requested_at) ?? 0,
  ),
);

/**
 * Working: by when the person last sent work, the last message sent into the
 * thread, or the last turn's request when there is none.
 */
export function sortWorkingBySend(threads: readonly ThreadSummary[]): ThreadSummary[] {
  return newestFirst(threads, sentMs);
}

const wakesMs = perSummary((thread) => ms(thread.snoozed_until) ?? 0);

/** Snoozed: the earliest wake first. */
export function sortSnoozed(threads: readonly ThreadSummary[]): ThreadSummary[] {
  return [...threads].sort((left, right) => wakesMs(left) - wakesMs(right) || byId(left, right));
}

/**
 * When a settled thread settled: `settled_at`, or its last activity when the
 * stamp is missing or malformed (an older daemon).
 */
export function settledTimestamp(thread: ThreadSummary): number {
  const settled = ms(thread.settled_at);
  if (settled !== null) return settled;
  const activity = [
    thread.last_user_message_at,
    thread.last_turn_requested_at,
    thread.last_turn_completed_at,
  ]
    .map(ms)
    .filter((value): value is number => value !== null);
  if (activity.length > 0) return Math.max(...activity);
  return ms(thread.last_activity) ?? 0;
}

const settledMs = perSummary(settledTimestamp);

/** Settled: newest settlement first; ties by id so the order is stable. */
export function sortSettled(threads: readonly ThreadSummary[]): ThreadSummary[] {
  return newestFirst(threads, settledMs);
}

export type InboxPartition = Record<ThreadSection, ThreadSummary[]>;

export type PartitionOptions = {
  now: number;
  /** The per-device Working section; off folds Working threads into Active. */
  workingSection: boolean;
  /** Project folders list Active by the last send, as T3's grouped mode does. */
  sortActiveBySend?: boolean;
  /**
   * Whether a thread is in a thread group its computer lists (ADR-145). A
   * grouped thread stays with its group in Active instead of moving to
   * Working while it runs, as in T3.
   */
  inGroup?: (thread: ThreadSummary) => boolean;
};

/**
 * Splits threads into the five sections and sorts each the way T3 does.
 * Archived threads are in none of them.
 */
export function partitionThreads(
  threads: readonly ThreadSummary[],
  options: PartitionOptions,
): InboxPartition {
  const parts: InboxPartition = { pinned: [], active: [], working: [], snoozed: [], settled: [] };
  for (const thread of threads) {
    // A side chat lives under its thread, never as a row of its own (ADR-112).
    if (thread.side_chat_of != null || isArchived(thread)) continue;
    const section = threadSection(thread, options.now, options.workingSection);
    parts[section === "working" && options.inGroup?.(thread) ? "active" : section].push(thread);
  }
  return {
    pinned: sortPinnedByOrderKey(parts.pinned),
    active: options.sortActiveBySend
      ? sortWorkingBySend(parts.active)
      : options.workingSection
        ? sortInboxByReturn(parts.active)
        : sortActiveByOrderKey(parts.active),
    working: sortWorkingBySend(parts.working),
    snoozed: sortSnoozed(parts.snoozed),
    settled: sortSettled(parts.settled),
  };
}

/** The sidebar's layout preferences that change the partition. */
export type InboxLayout = {
  workingSection: boolean;
  groupByProject: boolean;
  /** Whether a row is in a thread group its computer lists (ADR-145). */
  inGroup?: (thread: ThreadSummary) => boolean;
};

/**
 * The partition the sidebar and the phone inbox show for the current search
 * and filter. Project folders turn the Working section off and sort Active by
 * the last send, as T3's grouped mode does.
 */
/**
 * The parts of the app state the inbox is built from. A component reads these
 * fields one by one (`useInboxInput`), never the whole state, so a streamed
 * token, which changes only a thread's log, does not rebuild the list
 * (ADR-114). `threads` are the merged rows, pending actions included.
 */
export type InboxInput = Pick<AppState, "threads" | "hosts"> & {
  ui: Pick<UiState, "query" | "filter">;
};

export function inboxForState(state: InboxInput, now: number, layout: InboxLayout): InboxPartition {
  const visible = Object.values(state.threads).filter(
    (thread) =>
      matchesQuery(thread, state.ui.query, state.hosts[thread.host]?.name) &&
      matchesFilter(thread, state.ui.filter, now, state.hosts[thread.host]?.name),
  );
  return partitionThreads(visible, {
    now,
    workingSection: layout.workingSection && !layout.groupByProject,
    sortActiveBySend: layout.groupByProject,
    // Project folders hold Active; thread groups list only in the one list.
    ...(layout.inGroup && !layout.groupByProject ? { inGroup: layout.inGroup } : {}),
  });
}

/**
 * The thread actually on screen, which a closed section or folder still
 * reveals (T3's route thread, `routeRowThreadKey`): the thread route's own
 * thread, or the selected thread while the IDE shows it. Back to the Inbox,
 * a settings page or any other page has none, so a collapsed shelf shows
 * nothing even though the selection still remembers the last thread.
 */
export function routeThreadId(route: Route, selectedId: string | null): string | null {
  if (route.kind === "thread") return route.threadId;
  if (route.kind === "ide") return selectedId;
  return null;
}

/**
 * The rows of a folded section that still show: none while it is closed,
 * except the open thread, which T3 keeps visible so the person never loses it.
 */
export function shelfRows(
  threads: readonly ThreadSummary[],
  open: boolean,
  selectedId: string | null,
): ThreadSummary[] {
  if (open) return [...threads];
  return threads.filter((thread) => thread.thread_id === selectedId);
}

/** Settled's visible tail: the first `count` rows, plus the open thread if it is further down. */
export function settledTail(
  threads: readonly ThreadSummary[],
  count: number,
  selectedId: string | null,
): ThreadSummary[] {
  const visible = threads.slice(0, count);
  if (selectedId && !visible.some((thread) => thread.thread_id === selectedId)) {
    const selected = threads.find((thread) => thread.thread_id === selectedId);
    if (selected) visible.push(selected);
  }
  return visible;
}

/** What the list currently shows beyond the partition itself. */
export type InboxView = {
  /** Which folding sections are open. */
  open: Record<ShelfSection, boolean>;
  /** The thread on screen (`routeThreadId`), which a closed section still shows. */
  selectedId: string | null;
  /** How many Settled rows the "Show more" tail shows. */
  settledCount: number;
  /**
   * With "Group by project" on, each folder's shown rows in folder order;
   * they replace Active, and a closed folder contributes none.
   */
  folders?: ReadonlyArray<readonly ThreadSummary[]> | undefined;
  /**
   * With thread groups listed (ADR-145), Pinned's and Active's shown rows in
   * group order, a closed group's rows left out.
   */
  grouped?: { pinned: readonly ThreadSummary[]; active: readonly ThreadSummary[] } | undefined;
};

/** The Settled rows the shelf shows: its tail while open, else only the open thread. */
export function settledShown(
  threads: readonly ThreadSummary[],
  open: boolean,
  count: number,
  selectedId: string | null,
): ThreadSummary[] {
  return open ? settledTail(threads, count, selectedId) : shelfRows(threads, false, selectedId);
}

/**
 * The rows the list renders, in order, as T3's `orderedThreads`: Pinned,
 * Active (or the open folders' rows), then each folding section's rows while
 * it is open (and the open thread while it is closed), with Settled cut at
 * its "Show more" tail. Next and Previous thread walk this, so they never
 * land on a row the person cannot see.
 */
export function visibleInboxOrder(parts: InboxPartition, view: InboxView): ThreadSummary[] {
  const { open, selectedId } = view;
  return [
    ...(view.grouped ? view.grouped.pinned : parts.pinned),
    ...(view.folders ? view.folders.flat() : view.grouped ? view.grouped.active : parts.active),
    ...shelfRows(parts.working, open.working, selectedId),
    ...shelfRows(parts.snoozed, open.snoozed, selectedId),
    ...settledShown(parts.settled, open.settled, view.settledCount, selectedId),
  ];
}

/** Every thread in list order (Pinned, Active, Working, Snoozed, Settled). */
export function inboxOrder(parts: InboxPartition): ThreadSummary[] {
  return SECTION_ORDER.flatMap((section) => parts[section]);
}

/** The list filter's search: the palette's matcher (`lib/threadSearch`). */
export function matchesQuery(thread: ThreadSummary, query: string, hostName?: string): boolean {
  return threadMatches(thread, parseSearchQuery(query), hostName);
}

export function matchesFilter(
  thread: ThreadSummary,
  filter: ThreadFilterState,
  now: number,
  hostName?: string,
): boolean {
  if (filter.host && thread.host !== filter.host) return false;
  if (filter.harness && thread.harness !== filter.harness) return false;
  if (filter.needsAttention && !needsAttention(thread, now)) return false;
  if (filter.unread && !isUnread(thread)) return false;
  if (filter.host && !hostName) return false;
  return true;
}

export function harnessOptions(state: AppState): Array<{ harness: HarnessKind; host: HostId }> {
  const seen = new Set<string>();
  const options: Array<{ harness: HarnessKind; host: HostId }> = [];
  for (const host of Object.values(state.hosts)) {
    if (!hostEnabled(host)) continue;
    for (const harness of host.harnesses) {
      const key = `${host.host_id}:${harness}`;
      if (seen.has(key)) continue;
      seen.add(key);
      options.push({ harness, host: host.host_id });
    }
  }
  return options;
}
