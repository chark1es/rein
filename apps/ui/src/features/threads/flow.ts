/**
 * Working through threads like an inbox you clear (ADR-110), after T3 Code's
 * "Send and go to next" and settle-then-next (`planForwardNavigation`).
 *
 * The next thread is planned from the list as the person sees it at the
 * moment they act, before the action moves anything: the rows after the open
 * thread, skipping settled and snoozed ones. When the action lands the plan is
 * checked again, since another device may have settled or snoozed a
 * candidate meanwhile. With nothing after it, the person gets a new draft in
 * the same project, so the inbox never strands them on a thread they are done
 * with.
 */
import { folderRows, projectGroupsFor } from "@/features/projects/store";
import { closedGroups, groupsOnFor } from "@/features/threads/groups";
import { getThreadSettings } from "@/features/threads/settings";
import { getSettledTailCount } from "@/features/threads/settledTail";
import type { ThreadSummary } from "@/gen";
import {
  inboxForState,
  inboxOrder,
  isArchived,
  isSettled,
  isSnoozed,
  routeThreadId,
  visibleInboxOrder,
} from "@/lib/inbox";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import {
  archiveThread,
  fixedThreadId,
  getState,
  type NewThreadTarget,
  navigate,
  openNewThread,
  openThread,
  screenMark,
  settleThread,
  settleThreads,
  summaryOf,
  toggleSettle,
  unarchiveThread,
} from "@/lib/store/appStore";
import { mergedRows, splitThreadId } from "@/lib/store/machines";
import { groupOf, mergeGroups, sectionUnits, shownUnitRows } from "@/lib/threadGroups";

type State = ReturnType<typeof getState>;

/** The rows the sidebar renders, in its order (closed sections, folders and the Settled tail cut). */
export function renderedThreadOrder(state: State, now: number = Date.now()): ThreadSummary[] {
  const settings = getThreadSettings();
  // The list shows every connected computer's threads (ADR-115).
  const merged = mergedRows(state);
  const inGroups = groupsOnFor(state);
  const parts = inboxForState({ ...state, ...merged }, now, {
    workingSection: settings.workingSection,
    groupByProject: settings.groupByProject,
    inGroup: (thread) => groupOf(thread, inGroups) !== null,
  });
  // Only the thread on screen is revealed in a closed section or folder, as
  // the list renders it; the remembered selection alone reveals nothing.
  const revealId = routeThreadId(state.ui.route, state.ui.selectedThreadId);
  // Every connected computer's folders, as the sidebar builds them (ADR-134).
  const folders = settings.groupByProject
    ? folderRows(
        projectGroupsFor(state, parts.active, Object.values(merged.threads)),
        state.ui.layout.closedProjects,
        revealId,
      )
    : undefined;
  // Thread groups (ADR-145) reorder Pinned and Active, and a closed group
  // shows only the thread on screen.
  const groups = folders ? null : mergeGroups(inboxOrder(parts), inGroups);
  const grouped =
    groups && groups.size > 0
      ? {
          pinned: shownUnitRows(
            sectionUnits(parts.pinned, "pinned", groups, inGroups),
            closedGroups(),
            revealId,
          ),
          active: shownUnitRows(
            sectionUnits(parts.active, "active", groups, inGroups),
            closedGroups(),
            revealId,
          ),
        }
      : undefined;
  return visibleInboxOrder(parts, {
    open: settings.openSections,
    selectedId: revealId,
    settledCount: getSettledTailCount(),
    folders,
    grouped,
  });
}

/** Whether a thread can be moved to: it is still listed, and neither settled nor snoozed. */
function stillOpen(thread: ThreadSummary | undefined, now: number): thread is ThreadSummary {
  return thread !== undefined && !isSettled(thread) && !isSnoozed(thread, now);
}

/**
 * The threads to try after `threadId`, in list order: the rows after it, then
 * (with `wrap`) the rows before it, never settled or snoozed ones nor those in
 * `skip`. Empty when the thread is not in the list.
 */
export function forwardCandidates(
  order: readonly ThreadSummary[],
  threadId: string,
  options: { wrap: boolean; now: number; skip?: ReadonlySet<string> },
): string[] {
  const index = order.findIndex((thread) => thread.thread_id === threadId);
  if (index < 0) return [];
  const after = order.slice(index + 1);
  const before = options.wrap ? order.slice(0, index) : [];
  return [...after, ...before]
    .filter(
      (thread) =>
        thread.thread_id !== threadId &&
        !options.skip?.has(thread.thread_id) &&
        stillOpen(thread, options.now),
    )
    .map((thread) => thread.thread_id);
}

/** Where a new draft after `thread` opens: the same project, or a chat on the same host. */
export function newDraftTarget(thread: ThreadSummary): NewThreadTarget {
  return thread.chat
    ? { host: thread.host, chat: true }
    : { host: thread.host, workspace: thread.project_path ?? thread.workspace_path };
}

/** A planned move: run it once the action that prompted it has landed. */
export type ForwardPlan = () => void;

/**
 * Snapshots where to go after `threadId`, while it is still in its place.
 * `wrap` continues from the top of the list (settling); send-and-next stops
 * at the end and opens a new draft instead, as T3 does.
 */
export function planForward(
  threadId: string,
  options: { wrap: boolean; skip?: ReadonlySet<string> },
  state: State = getState(),
): ForwardPlan {
  const now = Date.now();
  const candidates = forwardCandidates(renderedThreadOrder(state, now), threadId, {
    ...options,
    now,
  });
  const source = summaryOf(threadId, state);
  return () => {
    const latest = getState();
    const at = Date.now();
    // A candidate on another computer is looked up there (ADR-115).
    const next = candidates.find((id) => stillOpen(summaryOf(id, latest), at));
    if (next) {
      openThread(next);
      return;
    }
    if (source) {
      navigate({ kind: "inbox" });
      openNewThread(newDraftTarget(source));
    }
  };
}

/** Whether `threadId` is the thread open on screen. */
export function isOpenThread(threadId: string, state: State = getState()): boolean {
  return state.ui.route.kind === "thread" && state.ui.route.threadId === threadId;
}

/**
 * Phone screens push a thread over the inbox, so finishing one returns there
 * rather than opening the next; only wider layouts advance. A window for one
 * conversation stays on it. Every path that moves on (settle, sweep,
 * send-and-next) asks this.
 */
export function advancesHere(): boolean {
  if (isConversationWindow()) return false;
  try {
    return !window.matchMedia("(max-width: 639px)").matches;
  } catch {
    return true;
  }
}

/**
 * Send and go to next: the move to plan when a send leaves `threadId`, or
 * null on a phone or in a conversation's own window, where the person stays
 * on the thread they wrote in.
 */
export function planSendAndNext(threadId: string): ForwardPlan | null {
  return advancesHere() ? planForward(threadId, { wrap: false }) : null;
}

/**
 * Settles a thread; when it is the one on screen, moves on to the next thread
 * (T3's settle-then-next). A failed settle ends on the thread it was about.
 */
export function settleAndAdvance(threadId: string): Promise<boolean> {
  return putAwayAndAdvance(threadId, settleThread);
}

/** {@link settleAndAdvance}, into the archive. */
export function archiveAndAdvance(threadId: string): Promise<boolean> {
  return putAwayAndAdvance(threadId, archiveThread);
}

async function putAwayAndAdvance(
  threadId: string,
  putAway: (threadId: string) => Promise<boolean>,
): Promise<boolean> {
  const plan =
    isOpenThread(threadId) && advancesHere() ? planForward(threadId, { wrap: true }) : null;
  return advanceWith(threadId, plan, () => putAway(threadId));
}

/**
 * Puts the open thread away and moves on: at the press when the list already
 * shows it put away (ADR-296), else once the daemon took it. A refusal comes
 * back to the thread, unless the person opened something else meanwhile, a
 * new-thread draft included.
 */
async function advanceWith(
  openId: string,
  plan: ForwardPlan | null,
  putAway: () => Promise<boolean>,
): Promise<boolean> {
  // The next thread may be another computer's; the way back names this one.
  const back = fixedThreadId(openId);
  const before = summaryOf(openId);
  const sent = putAway();
  if (!plan) return sent;
  // Only a change made just now: a settled thread being archived was put away already.
  const thread = summaryOf(openId);
  if (thread && thread !== before && isSettled(thread) && isOpenThread(openId)) {
    plan();
    const moved = screenMark();
    const ok = await sent;
    // A lost answer may have settled it: it still shows as settled then, and
    // its next summary decides. Only a refusal has put it back in the list.
    const now = summaryOf(back);
    if (!ok && now && !isSettled(now) && screenMark() === moved) openThread(back);
    return ok;
  }
  const ok = await sent;
  // The person may have opened something else while it was on its way.
  if (ok && isOpenThread(openId)) plan();
  return ok;
}

/**
 * Settles several threads; if the open one is among them, moves past all of
 * them. The ids may be plain or fixed to their computer (`t_1@@m`), as a
 * multi-select's are, so the open thread is matched by its computer.
 */
export async function settleManyAndAdvance(threadIds: readonly string[]): Promise<void> {
  const state = getState();
  const openId = state.ui.route.kind === "thread" ? state.ui.route.threadId : null;
  const openFixed = openId === null ? null : fixedThreadId(openId, state);
  const openAsked = threadIds.find((id) => fixedThreadId(id, state) === openFixed);
  const plan =
    openId && openAsked !== undefined && advancesHere()
      ? planForward(
          openId,
          { wrap: true, skip: new Set(threadIds.flatMap((id) => [id, listedId(id, state)])) },
          state,
        )
      : null;
  if (!openId || openAsked === undefined) {
    await settleThreads(threadIds);
    return;
  }
  // The daemon accepting the open thread's settle is what counts: its new
  // projection comes in a separate frame, possibly after this resolves.
  await advanceWith(openId, plan, async () => (await settleThreads(threadIds)).has(openAsked));
}

/** A thread's id as the list names it: plain for the computer in front's own. */
function listedId(id: string, state: State): string {
  const { machine, threadId } = splitThreadId(id);
  return machine !== null && machine === state.focus ? threadId : id;
}

/** T3's Settle shortcut: settles (and moves on), un-settles, or restores an archived thread. */
export function toggleSettleAndAdvance(threadId: string): void {
  const summary = summaryOf(threadId);
  if (!summary) return;
  if (isArchived(summary)) void unarchiveThread(threadId);
  else if (isSettled(summary)) toggleSettle(threadId);
  else void settleAndAdvance(threadId);
}
