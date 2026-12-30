/**
 * Undo for unpin, settle, snooze and archive, ported from T3 Code's
 * `threadUndo.ts` and `showThreadUndoNotice.ts`.
 *
 * After one of those actions a notice offers Undo for five seconds. The plan
 * is taken from the thread as it was *before* the action, so Undo restores
 * its place: undoing a settle un-settles with the old `unsettled_at`, then
 * restores the pin (with its order key) or the Active order key, then the
 * snooze. Consecutive actions of the same kind undo together, and a newer
 * action on the same thread cancels an older Undo that would fight it (a
 * pin cancels pending settle and snooze Undos, a settle cancels pending pin
 * and snooze Undos).
 *
 * This module holds no client: the store passes the step runner in, so it
 * stays free of the app store and testable on its own.
 */

export type ThreadUndoStep =
  | { action: "unsettle"; restoreUnsettledAt?: string | null }
  | { action: "unsnooze" }
  | { action: "pin"; orderKey?: string }
  | { action: "reorderActive"; orderKey: string }
  | { action: "snooze"; snoozedUntil: string }
  /**
   * A daemon older than ADR-056 places a thread only by moving it between
   * its three tabs, so a settle is undone by moving it back to the tab (and
   * pin) it had.
   */
  | { action: "legacyMove"; tab: LegacyTab; pinned: boolean };

/** The tabs of a daemon older than ADR-056. */
export type LegacyTab = "working" | "done" | "settled";

export type ThreadUndoPlan = readonly [ThreadUndoStep, ...ThreadUndoStep[]];

/** The fields a plan reads, from the thread before the action. */
export type UndoThreadState = {
  pinnedAt?: string | null;
  pinOrderKey?: string | null;
  activeOrderKey?: string | null;
  unsettledAt?: string | null;
  snoozedUntil?: string | null;
  /**
   * Set only for a daemon older than ADR-056: the legacy tab the thread was
   * in, which is all such a daemon can restore.
   */
  legacyTab?: LegacyTab | null;
};

export type UndoKind = "settle" | "snooze" | "pin" | "archive";

export function planThreadUndo(
  action: "settle" | "snooze" | "unpin",
  thread?: UndoThreadState | null,
): ThreadUndoPlan {
  // Snoozing a snoozed thread again replaced its time; Undo brings that back.
  if (action === "snooze") {
    return thread?.snoozedUntil != null
      ? [{ action: "snooze", snoozedUntil: thread.snoozedUntil }]
      : [{ action: "unsnooze" }];
  }
  const pin: ThreadUndoStep = {
    action: "pin",
    ...(thread?.pinOrderKey != null ? { orderKey: thread.pinOrderKey } : {}),
  };
  // Pinning clears the snooze on the daemon, so the snooze is restored after it.
  const snooze: ThreadUndoStep[] =
    thread?.snoozedUntil != null ? [{ action: "snooze", snoozedUntil: thread.snoozedUntil }] : [];
  if (action === "unpin") return [pin, ...snooze];
  // An older daemon's settle is a move between tabs: it keeps the snooze and
  // knows no order keys, so moving back to the old tab and pin is the whole
  // Undo. Its protocol has no request that clears a hand-set move (Reopen
  // is not a request there), so the restored move, like the settle it
  // undoes, holds until the thread's next turn starts.
  if (thread?.legacyTab != null) {
    const pinned = thread.pinnedAt != null;
    return [{ action: "legacyMove", tab: pinned ? "working" : thread.legacyTab, pinned }];
  }
  // Settling clears a manual Active position; a pinned thread is placed by its pin instead.
  const placement: ThreadUndoStep[] =
    thread?.pinnedAt != null
      ? [pin]
      : thread?.activeOrderKey != null
        ? [{ action: "reorderActive", orderKey: thread.activeOrderKey }]
        : [];
  const unsettle: ThreadUndoStep =
    thread == null
      ? { action: "unsettle" }
      : { action: "unsettle", restoreUnsettledAt: thread.unsettledAt ?? null };
  return [unsettle, ...placement, ...snooze];
}

/**
 * Runs a plan's steps in order and stops at the first failure. A snooze whose
 * time has already passed is skipped, because the daemon refuses an expired
 * snooze; one that is the whole Undo wakes the thread instead, as that time
 * would have by now.
 */
export async function executeThreadUndo(
  plan: ThreadUndoPlan,
  execute: (step: ThreadUndoStep) => Promise<boolean>,
  now: () => number = Date.now,
): Promise<boolean> {
  const expired = (step: ThreadUndoStep) =>
    step.action === "snooze" && Date.parse(step.snoozedUntil) <= now();
  let ok = await execute(expired(plan[0]) ? { action: "unsnooze" } : plan[0]);
  for (const step of plan.slice(1)) {
    if (!ok) return false;
    if (expired(step)) continue;
    ok = await execute(step);
  }
  return ok;
}

// ---------------------------------------------------------------------------
// Claims: a newer action invalidates an older Undo for the same thread.
// ---------------------------------------------------------------------------

export type UndoClaim = {
  isCurrent: () => boolean;
  finish: () => void;
  /** Whether nothing was typed or pressed since the action, so mod+z can only mean it. */
  isLatest: () => boolean;
  /** Its place among the actions, by when they were pressed and not by when they ended. */
  readonly order: number;
};

/** One press: how often mod+z had been handed back by then, and its place among all. */
export type UndoPress = { readonly releases: number; readonly order: number };

const currentActions = new Map<string, symbol>();
const claimListeners = new Set<() => void>();

function claimKey(kind: UndoKind, threadId: string): string {
  return `${kind}\u0000${threadId}`;
}

function notifyClaims(): void {
  for (const listener of claimListeners) listener();
}

/** The press of now, for a claim that is only made once its action was answered. */
export function undoPress(): UndoPress {
  presses += 1;
  return { releases, order: presses };
}

export function beginUndoClaim(
  kind: UndoKind,
  threadId: string,
  press: UndoPress = undoPress(),
): UndoClaim {
  const key = claimKey(kind, threadId);
  const token = Symbol(key);
  currentActions.set(key, token);
  notifyClaims();
  const isCurrent = () => currentActions.get(key) === token;
  return {
    isCurrent,
    isLatest: () => releases === press.releases,
    order: press.order,
    finish: () => {
      if (!isCurrent()) return;
      currentActions.delete(key);
      notifyClaims();
    },
  };
}

export function invalidateUndo(kind: UndoKind, threadId: string): void {
  if (!currentActions.delete(claimKey(kind, threadId))) return;
  notifyClaims();
}

// ---------------------------------------------------------------------------
// The notice
// ---------------------------------------------------------------------------

/** What the notice says it can undo; the words come from the caller. */
export type UndoNoticeAction = "settled" | "snoozed" | "unpinned" | "archived";

export type UndoEntry = {
  action: UndoNoticeAction;
  claim: UndoClaim;
  undo: () => Promise<boolean>;
};

export type UndoNotice = { action: UndoNoticeAction; count: number };

/** How long the notice offers Undo after the latest action. */
export const UNDO_WINDOW_MS = 5_000;

type NoticeView = {
  /** Shows or replaces the notice; `null` hides it. */
  show: (notice: UndoNotice | null) => void;
  /** Says how many threads an Undo restored. */
  undone: (action: UndoNoticeAction, count: number) => void;
};

let view: NoticeView = { show: () => undefined, undone: () => undefined };
let live: UndoEntry[] = [];
let shown: UndoNotice | null = null;
/** The entries whose notice has been on screen. */
const offered = new WeakSet<UndoEntry>();
let expiry: ReturnType<typeof setTimeout> | undefined;
// A new notice owns mod+z even inside a text field, until the person presses
// another key or edits text; after that mod+z is the field's own undo again. That
// counts from the action: a notice that waited for a computer's answer comes late.
let shortcutClaimed = false;
/** How often a key or an edit has handed mod+z back so far. */
let releases = 0;
/** How many presses have had a place so far. */
let presses = 0;

/** The store wires the toast in once; tests pass a recorder. */
export function setUndoNoticeView(next: NoticeView): void {
  view = next;
}

function group(): UndoEntry[] {
  const latest = live.at(-1);
  if (!latest) return [];
  const entries: UndoEntry[] = [];
  for (let index = live.length - 1; index >= 0; index -= 1) {
    const entry = live[index];
    if (!entry || entry.action !== latest.action) break;
    entries.push(entry);
  }
  return entries;
}

function refresh(): void {
  live = live.filter((entry) => entry.claim.isCurrent());
  const latest = live.at(-1);
  const next: UndoNotice | null = latest ? { action: latest.action, count: group().length } : null;
  if (next === null) clearTimeout(expiry);
  for (const entry of group()) offered.add(entry);
  if (next?.action === shown?.action && next?.count === shown?.count) return;
  shown = next;
  view.show(next);
}

claimListeners.add(refresh);

/** The notice currently on screen, if any. */
export function currentUndoNotice(): UndoNotice | null {
  return shown;
}

/** Shows one Undo notice for the latest action (and any of the same kind before it). */
export function showUndoNotice(entry: UndoEntry): void {
  showUndoNotices([entry]);
}

/**
 * Shows one Undo notice for several actions taken together (T3's range
 * action): the notice appears once, already counting all of them, and one
 * Undo restores them all.
 */
export function showUndoNotices(entries: readonly UndoEntry[]): void {
  const current = entries.filter((entry) => entry.claim.isCurrent());
  if (current.length === 0) return;
  const [latest, notice] = [live.at(-1), shown];
  // A slow action ends after one that was pressed later: that one stays the latest,
  // and its notice on screen for as long as it had.
  live = [...live, ...current].sort((a, b) => a.claim.order - b.claim.order);
  if (current.some((entry) => entry.claim.isLatest())) shortcutClaimed = true;
  refresh();
  if (live.at(-1) !== latest || shown !== notice) expireLater();
}

/** Ends what has been offered after its time. What waited behind it has its own turn then. */
function expireLater(): void {
  clearTimeout(expiry);
  expiry = setTimeout(() => {
    const expired = live.filter((entry) => offered.has(entry));
    live = live.filter((entry) => !offered.has(entry));
    if (live.length > 0) expireLater();
    for (const { claim } of expired) claim.finish();
    refresh();
  }, UNDO_WINDOW_MS);
}

/** Undoes everything the notice names. Returns false when there was nothing to undo. */
export function undoLatestThreadAction(): boolean {
  const entries = group().filter((entry) => entry.claim.isCurrent());
  const action = entries[0]?.action;
  if (!action) return false;
  live = live.filter((entry) => !entries.includes(entry));
  // Claim before awaiting, so a second press cannot restore the same threads twice.
  for (const entry of entries) entry.claim.finish();
  refresh();
  // The one behind it is on screen now, for as long as any.
  if (live.length > 0) expireLater();
  void Promise.all(entries.map((entry) => entry.undo().catch(() => false))).then((results) => {
    const restored = results.filter(Boolean).length;
    if (restored > 0) view.undone(action, restored);
  });
  return true;
}

/** Whether mod+z should undo the notice even while a text field has focus. */
export function undoClaimsShortcut(): boolean {
  return shortcutClaimed && shown !== null;
}

/** Any other key press or text edit hands mod+z back to text fields. */
export function releaseUndoShortcut(): void {
  releases += 1;
  shortcutClaimed = false;
}

/**
 * Clears every pending Undo and takes its notice down. A reconnect uses it
 * (the store's ready handler), and so do tests.
 */
export function resetThreadUndo(): void {
  clearTimeout(expiry);
  live = [];
  currentActions.clear();
  shortcutClaimed = false;
  if (shown !== null) view.show(null);
  shown = null;
}
