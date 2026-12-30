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
import { i18n } from "@/lib/i18n";
import {
  inboxForState,
  inboxOrder,
  isArchived,
  isSettled,
  isSnoozed,
  routeThreadId,
  visibleInboxOrder,
} from "@/lib/inbox";
import { typedCount } from "@/lib/personInput";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import {
  archiveThread,
  fixedThreadId,
  getState,
  type NewThreadTarget,
  navigate,
  type OnRefused,
  openNewThread,
  openThread,
  settleThread,
  settleThreads,
  summaryOf,
  toggleSettle,
  unarchiveThread,
  untouchedMark,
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

/**
 * Whether `threadId` is the thread open on screen. Not under a new-thread draft,
 * whose route is still the thread's: moving on from there would close the draft.
 */
export function isOpenThread(threadId: string, state: State = getState()): boolean {
  const { route, newThreadOpen } = state.ui;
  return !newThreadOpen && route.kind === "thread" && route.threadId === threadId;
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
 * on the thread they wrote in. Whoever writes on there while the send is on its
 * way stays too, or the rest would land in the next thread's box.
 */
export function planSendAndNext(threadId: string): ForwardPlan | null {
  if (!advancesHere()) return null;
  const plan = planForward(threadId, { wrap: false });
  const typed = typedCount();
  return () => {
    if (typedCount() === typed) plan();
  };
}

/**
 * Settles a thread; when it is the one on screen, moves on to the next thread
 * (T3's settle-then-next). A refused settle ends on the thread it was about,
 * or offers it (`advanceWith`).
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
  putAway: (threadId: string, onRefused?: OnRefused) => Promise<boolean>,
): Promise<boolean> {
  if (!isOpenThread(threadId) || !advancesHere()) return putAway(threadId);
  return advanceWith(threadId, planForward(threadId, { wrap: true }), (onRefused) =>
    putAway(threadId, onRefused),
  );
}

/**
 * Puts the open thread away and moves on: at the press when the list already
 * shows it put away (ADR-296), else once the daemon took it. A refusal comes
 * back to the thread while the person has done nothing since the move. The next
 * thread's box has the focus by then, so after a key or a press they stay, and
 * the notice of the refusal offers to open the thread. A lost answer is not a
 * refusal, whatever the list shows of the thread by then.
 */
async function advanceWith(
  openId: string,
  plan: ForwardPlan,
  putAway: (onRefused: OnRefused) => Promise<boolean>,
): Promise<boolean> {
  // The next thread may be another computer's; the way back names this one.
  const back = fixedThreadId(openId);
  const before = summaryOf(openId);
  const typed = typedCount();
  let refused = false;
  /** The mark right after the move; null while the person is still on the thread. */
  let moved: string | null = null;
  const sent = putAway(() => {
    refused = true;
    if (moved === null || untouchedMark() === moved || !summaryOf(back)) return undefined;
    return { label: i18n.t("shell:threadActions.openThread"), onClick: () => openThread(back) };
  });
  // Only a change made just now: a settled thread being archived was put away already.
  const thread = summaryOf(openId);
  if (thread && thread !== before && isSettled(thread) && isOpenThread(openId)) {
    plan();
    moved = untouchedMark();
    const ok = await sent;
    if (refused && untouchedMark() === moved && summaryOf(back)) openThread(back);
    return ok;
  }
  const ok = await sent;
  // The person may have opened something else while it was on its way, or be writing here.
  if (ok && isOpenThread(openId) && typedCount() === typed) plan();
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
  if (!openId || openAsked === undefined || !isOpenThread(openId, state) || !advancesHere()) {
    await settleThreads(threadIds);
    return;
  }
  const plan = planForward(
    openId,
    { wrap: true, skip: new Set(threadIds.flatMap((id) => [id, listedId(id, state)])) },
    state,
  );
  // The daemon accepting the open thread's settle is what counts: its new
  // projection comes in a separate frame, possibly after this resolves.
  await advanceWith(openId, plan, async (onRefused) => {
    const settled = await settleThreads(threadIds, (id) =>
      id === openAsked ? onRefused(id) : undefined,
    );
    return settled.has(openAsked);
  });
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
