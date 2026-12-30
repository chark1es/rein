/**
 * Thread groups (ADR-145) for the app: whether each computer lists them,
 * the merged groups, the requests that change them, and what this device
 * remembers about them (which groups are closed, ungroups that still have to
 * reach a computer that was offline).
 *
 * A group lives on its members, each on its own computer, so a change to a
 * group is one request per computer that has a member. Every reply's rows
 * arrive as ordinary `thread_upserted` events.
 */

import { useMemo, useSyncExternalStore } from "react";
import type { ContinueInto } from "@/features/newThread/continueAfterAdd";
import type { ThreadGroup, ThreadId, ThreadSummary } from "@/gen";
import { useInboxInput } from "@/hooks/use-inbox-input";
import { setBounded } from "@/lib/boundedMap";
import { clientProto, protoError, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { i18n, translateNamespace } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { isSettled } from "@/lib/inbox";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import { changeKey, readKey, textsIn } from "@/lib/sharedKey";
import {
  type Answer,
  type AppState,
  answerOf,
  claimThreadUndo,
  clientFor,
  endPatch,
  fixedThreadId,
  getState,
  inThreadTurn,
  layPatches,
  type NewThreadPlace,
  type NewThreadTarget,
  openNewChat,
  openNewThreadOn,
  type PatchPlan,
  patchMachine,
  pinPlacedAt,
  pinThreadsQuietly,
  store,
  threadTarget,
  unpinThreadsQuietly,
  useApp,
} from "@/lib/store/appStore";
import {
  LOCAL_MACHINE,
  type MachineKey,
  machineOfRow,
  mergedRows,
  scopedThreadId,
} from "@/lib/store/machines";
import { shownThread } from "@/lib/store/pendingPatches";
import { keptDataTarget } from "@/lib/store/refusals";
import { inTurnOneByOne } from "@/lib/store/threadTurns";
import {
  asGroup,
  type InGroups,
  type MergedGroup,
  mergeGroups,
  newGroup,
  staleGroupNames,
} from "@/lib/threadGroups";
import { moveClosed } from "@/lib/threadMenu";
import { showUndoNotices, type UndoEntry, type UndoPress, undoPress } from "@/lib/threadUndo";
import { pushToast } from "@/lib/toast";
import { draftGroupDropped } from "./draftGroupDrop";
import { openGroupUnpin } from "./groupDialogs";
import { getThreadSettings } from "./settings";

export { dropDraftGroup } from "./draftGroupDrop";

// ---------------------------------------------------------------------------
// Which computers list groups
// ---------------------------------------------------------------------------

/**
 * One computer's connection fields: the store's own for the computer in
 * front, its copy in `elsewhere` otherwise (`sliceFor`, read straight from
 * the state so a selector needs nothing else).
 */
function sliceIn(key: MachineKey | null, state: AppState) {
  return key === null || key === state.focus ? state : state.elsewhere[key];
}

/** Every connected computer, the one in front first (`connectedMachines`). */
function machinesIn(state: AppState): MachineKey[] {
  const keys = state.focus === null ? [] : [state.focus];
  for (const key of Object.keys(state.elsewhere)) if (!keys.includes(key)) keys.push(key);
  return keys;
}

/** Whether a computer has Thread groups on (an older daemon has no switch). */
export function groupsOnMachine(key: MachineKey | null, state: AppState = getState()): boolean {
  return sliceIn(key, state)?.threadGroups === true;
}

/** Whether the computer of a merged-list id lists groups now. */
export function groupsOnRow(id: string, state: AppState = getState()): boolean {
  return groupsOnMachine(machineOfRow(id, state.focus), state);
}

/** Whether a merged-list row's computer lists groups. */
export function groupsOnFor(state: AppState): InGroups {
  return (thread) => groupsOnMachine(machineOfRow(thread.thread_id, state.focus), state);
}

/** Every connected computer's switch, as one string, so a selector compares equal. */
function switchesKey(state: AppState): string {
  return machinesIn(state)
    .map((key) => `${key}=${sliceIn(key, state)?.threadGroups ?? "-"}`)
    .join("\u0000");
}

/** `groupsOnFor`, kept stable while no computer's switch changes. */
export function useInGroups(): InGroups {
  const key = useApp(switchesKey);
  // biome-ignore lint/correctness/useExhaustiveDependencies: the switches string is the trigger; the state is read when a row asks.
  return useMemo(() => groupsOnFor(getState()), [key]);
}

/** Whether any connected computer lists groups. */
export function useAnyGroups(): boolean {
  return useApp((state) => machinesIn(state).some((key) => groupsOnMachine(key, state)));
}

/** Whether the thread `id` names is on a computer that lists groups. */
export function useGroupsFor(id: string | null | undefined): boolean {
  return useApp((state) => (id ? groupsOnMachine(machineOfRow(id, state.focus), state) : false));
}

/** Every group the connected computers' rows make up, by id. */
export function useThreadGroups(): Map<string, MergedGroup> {
  const input = useInboxInput();
  const inGroups = useInGroups();
  return useMemo(
    () => mergeGroups(Object.values(input.threads), inGroups),
    [input.threads, inGroups],
  );
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/** What went wrong with one of several requests, and on which computer. */
type Problem = { error: unknown; key: MachineKey | null };

/**
 * Says once what went wrong: that a change of threads failed, or, when none was
 * refused, that it may not have arrived (ADR-210).
 */
function told(title: string, problems: readonly Problem[]): void {
  const refusal = problems.find(({ error }) => answerOf(error) !== "unclear");
  if (refusal) {
    failed(title, refusal.error);
    return;
  }
  const lost = problems[0];
  if (!lost) return;
  const { machines, focus } = getState();
  const computer = machines[lost.key ?? focus ?? LOCAL_MACHINE]?.name;
  pushToast({
    variant: "info",
    title: i18n.t("shell:threadActions.mayNotHaveSent", {
      host: computer || i18n.t("shell:threadActions.theHost"),
    }),
    description: i18n.t("shell:threadActions.mayNotHaveSentHint"),
  });
}

function failed(title: string, error: unknown): void {
  const proto = toProtoError(error);
  pushToast({ variant: "error", title, description: joinSentences([proto.message, proto.hint]) });
}

/** A new group named `name`, made on this device. */
export function makeGroup(name: string): ThreadGroup {
  return newGroup(name, new Date(), () =>
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`,
  );
}

/** Whether a computer can take a group write now: connected and online. */
function reachable(key: MachineKey | null, state: AppState = getState()): boolean {
  return clientFor(key) !== null && sliceIn(key, state)?.connection.status === "online";
}

/**
 * Puts threads (merged-list ids) in `group`, or takes them out with `null`.
 * A thread whose computer does not list groups (switched off, or a daemon
 * from before them) is never asked; each thread is asked on its own, so one
 * failure does not stop the rest. A thread leaves the group it shows now, and
 * no other (`leaveGroup`).
 */
export async function setThreadsGroup(
  ids: readonly string[],
  group: ThreadGroup | null,
): Promise<boolean> {
  const problems: Problem[] = [];
  let ok = true;
  const now = Date.now();
  const asked = ids.map((id) => ({
    ...threadTarget(id),
    id,
    // Read at the press: what is on screen then is what it is taken out of.
    from: group === null ? groupLeft(id) : null,
  }));
  // Every row moves now (ADR-296), though a group lists its threads in the
  // order they joined, so the requests still go one by one, each in its own
  // thread's line from now on.
  const patches = layPatches(
    asked.map(({ id, key }, index) => ({
      changes: groupsOnMachine(key)
        ? [{ threadId: id, change: joining(group, new Date(now + index).toISOString()) }]
        : [],
    })),
  );
  await inTurnOneByOne(
    asked,
    ({ key, threadId }) => [lineOf(key, threadId)],
    async ({ key, threadId, client, from }, index) => {
      let answer: Answer = "refused";
      let hasLeft = true;
      if (client && groupsOnMachine(key)) {
        taken.delete(lineOf(key, threadId));
        try {
          if (group === null) hasLeft = from !== null && (await leaveGroup(key, threadId, from));
          else await client.request({ type: "set_thread_group", thread_id: threadId, group });
          answer = "accepted";
          setBounded(taken, lineOf(key, threadId), group?.id ?? null, TAKEN_MAX);
        } catch (caught) {
          answer = answerOf(caught);
          problems.push({ error: caught, key });
        }
      }
      // Not in that group any more: its row shows at once where it is instead.
      endPatch(patches[index] ?? null, hasLeft ? answer : "refused");
      if (answer !== "accepted") ok = false;
    },
  );
  told(
    i18n.t(group ? "sidebar:groups.toasts.joinFailed" : "sidebar:groups.toasts.leaveFailed"),
    problems,
  );
  return ok;
}

/** The group each thread's computer last took it into for this device; `null` for out of one. */
const taken = new Map<string, string | null>();
const TAKEN_MAX = 200;

/** A thread's name in the line of its presses (`inThreadTurn`), from its computer's own id. */
function lineOf(key: MachineKey | null, threadId: ThreadId): string {
  return key === null ? threadId : scopedThreadId(key, threadId);
}

/**
 * Asks a thread's own computer when it joined `groupId`; null while it is not in
 * it. Its row here does not always know: it comes apart from the answer to a join,
 * and another device may have moved the thread since.
 */
async function askJoinedAt(
  key: MachineKey | null,
  threadId: ThreadId,
  groupId: string,
): Promise<string | null> {
  const answer = await clientFor(key)?.request({
    type: "get_thread",
    thread_id: threadId,
    since_seq: sliceIn(key, getState())?.threadSeqs[threadId] ?? 0,
    tail_turns: 1,
    skip_summaries: true,
  });
  const group = answer?.summary.group;
  return group?.id === groupId ? group.joined_at : null;
}

/** The group a thread is taken out of, and when it joined it where its computer has said so. */
type Leaving = { id: string; joinedAt: string | null };

/** What "out of its group" means for a thread (a merged-list id) now, or null for none. */
function groupLeft(id: string): Leaving | null {
  const { key, threadId } = threadTarget(id);
  const slice = sliceIn(key, getState());
  const listed = slice?.threads[threadId]?.group;
  const group = (slice && shownThread(slice, threadId)?.group) ?? listed;
  return group
    ? { id: group.id, joinedAt: isSameJoin(group, listed) ? group.joined_at : null }
    : null;
}

/**
 * Whether a thread shows the very join its computer listed. The same group is not
 * enough: moved out and back again, it shows a join that is still on its way.
 */
function isSameJoin(shown: ThreadSummary["group"], listed: ThreadSummary["group"]): boolean {
  return shown?.id === listed?.id && shown?.joined_at === listed?.joined_at;
}

/**
 * Takes a thread out of the group it was in at the press, and out of no other:
 * while the request waited for an earlier press, another device may have moved
 * it, or that press was refused. An older daemon can confirm it already left,
 * but cannot make the check and removal together.
 */
async function leaveGroup(
  key: MachineKey | null,
  threadId: ThreadId,
  from: Leaving,
): Promise<boolean> {
  const named = sliceIn(key, getState())?.ungroupMembers === true;
  const at = (named ? from.joinedAt : null) ?? (await askJoinedAt(key, threadId, from.id));
  if (at === null) return false;
  if (!named) {
    const { machines, focus } = getState();
    const computer = machines[key ?? focus ?? LOCAL_MACHINE]?.name;
    throw new ReinRequestError(
      protoError(
        "unsupported",
        i18n.t("sidebar:groups.toasts.leaveUpdate", {
          computer: computer || i18n.t("shell:threadActions.theHost"),
        }),
      ),
    );
  }
  await clientFor(key)?.request({
    type: "ungroup_threads",
    group_id: from.id,
    joined_before: at,
    thread_ids: [threadId],
  });
  return true;
}

/** A thread as it reads in `group` (in none with `null`), joined at `at` if it was not in it. */
function joining(group: ThreadGroup | null, at: string): PatchPlan["changes"][number]["change"] {
  return (thread) => {
    const { group: current, ...rest } = thread;
    if (group === null) return rest;
    const joinedAt = current?.id === group.id ? current.joined_at : at;
    return { ...rest, group: { ...group, joined_at: joinedAt } };
  };
}

/** The computers that hold a group's members, each once. */
function memberMachines(group: MergedGroup, state: AppState = getState()): MachineKey[] {
  const keys = new Set<MachineKey>();
  for (const member of group.members) {
    const key = machineOfRow(member.thread_id, state.focus);
    if (key !== null) keys.add(key);
  }
  return [...keys];
}

/**
 * One group write on every computer it concerns (ADR-145): each online
 * computer is asked on its own, and a failure there never stops the next;
 * a computer that is not online, or whose request failed, is remembered as
 * pending and asked again once it is back (`syncThreadGroups`). A failure
 * raises one notice. Answers whether every online computer took it. The
 * members on online computers read as `next` at once (ADR-296), but for those
 * that `stays` names. While one computer is asked, another can be paired in the
 * next one's place: it has none of these members, and may have the same group. It is
 * not asked, and what waits stays the first one's.
 */
async function eachComputer(
  group: MergedGroup,
  next: ThreadGroup | null,
  machines: readonly MachineKey[],
  /**
   * What to keep for a computer that cannot take it now, asked once it could
   * not; null when nothing can wait.
   */
  later: (key: MachineKey) => PendingWrite | null,
  send: (key: MachineKey) => Promise<boolean>,
  failure: string,
  stays: (key: MachineKey, member: ThreadSummary) => boolean = () => false,
): Promise<boolean> {
  const problems: Problem[] = [];
  let ok = true;
  const pressedAt = Date.now();
  const front = getState().focus;
  const targets = new Map(machines.map((key) => [key, keptDataTarget(key)]));
  const membersOn = (key: MachineKey) =>
    group.members.filter((member) => machineOfRow(member.thread_id, front) === key);
  const lines = new Map(
    machines.map((key) => [key, membersOn(key).map((member) => fixedThreadId(member.thread_id))]),
  );
  const patches = layPatches(
    machines.map((key) => ({
      changes: membersOn(key)
        .filter((member) => !stays(key, member))
        .map((member) => ({
          threadId: member.thread_id,
          change: joining(next, member.group?.joined_at ?? ""),
        })),
    })),
  );
  await inTurnOneByOne(
    machines,
    (key) => lines.get(key) ?? [],
    async (key, index) => {
      const patch = patches[index] ?? null;
      let answer: Answer = "refused";
      const target = targets.get(key) ?? keptDataTarget(key);
      if (!reachable(key) || keptDataTarget(key) !== target) {
        endPatch(patch, answer);
        const write = later(key);
        if (write) {
          remember(write, pressedAt, target);
          return;
        }
        ok = false;
        const error = new ReinRequestError(clientProto("internal", "notConnected"));
        problems.push({ error, key });
        return;
      }
      try {
        if (await send(key)) answer = "accepted";
      } catch (caught) {
        answer = answerOf(caught);
        problems.push({ error: caught, key });
      }
      endPatch(patch, answer);
      const write = later(key);
      if (answer === "accepted") {
        // Anything older still waiting for this computer is covered now.
        if (write) forget(write, pressedAt, target);
        return;
      }
      ok = false;
      if (write) rememberFailed(write, pressedAt, target);
    },
  );
  told(failure, problems);
  return ok;
}

/**
 * Renames a group on every computer with a member. A computer that cannot
 * be reached now takes the new name when it is back.
 */
export async function renameThreadGroup(group: MergedGroup, name: string): Promise<boolean> {
  const renamed: ThreadGroup = { id: group.id, name, named_at: new Date().toISOString() };
  return eachComputer(
    group,
    renamed,
    memberMachines(group),
    (machine) => ({ kind: "rename", machine, group: renamed }),
    async (key) => {
      await clientFor(key)?.request({ type: "rename_thread_group", group: renamed });
      return true;
    },
    i18n.t("sidebar:groups.toasts.renameFailed"),
  );
}

/**
 * A join time as a string that sorts in time order at full precision:
 * `Date.parse` keeps only milliseconds, and a daemon from before millisecond
 * stamps wrote microseconds, so two joins in one millisecond would tie.
 */
function joinOrder(at: string): string {
  const ms = Date.parse(at);
  const fraction = /\.(\d+)/.exec(at)?.[1] ?? "";
  return `${String(Number.isNaN(ms) ? 0 : Math.floor(ms / 1000)).padStart(16, "0")}.${fraction.padEnd(9, "0")}`;
}

/** The group a thread's own computer last listed it in, whatever its row shows meanwhile. */
function listedGroup(key: MachineKey, member: ThreadSummary, state: AppState) {
  const { threadId } = threadTarget(member.thread_id, state);
  return sliceIn(key, state)?.threads[threadId]?.group;
}

/**
 * The newest join time a computer listed for a group's members on it: an
 * ungroup takes out those, and never a thread that joined there later. Only
 * times that computer stamped count. A join this device has just asked for
 * shows with this device's time, and with a clock ahead of the computer's that
 * would take out threads other devices added since. Null when none is listed.
 */
export function newestJoin(group: MergedGroup, key: MachineKey, state: AppState): string | null {
  let newest: string | null = null;
  for (const member of group.members) {
    if (machineOfRow(member.thread_id, state.focus) !== key) continue;
    const listed = listedGroup(key, member, state);
    if (listed?.id !== group.id) continue;
    if (newest === null || joinOrder(listed.joined_at) > joinOrder(newest)) {
      newest = listed.joined_at;
    }
  }
  return newest;
}

/**
 * Takes every thread out of a group, on every computer with a member. A
 * computer this device cannot reach now is asked when it is back, for the
 * members it had then. A member whose join is still on its way has no time to
 * go by yet: once the join is answered, a second request takes out that thread
 * alone, by the time of that join. A later cutoff for the whole group would also
 * take out what other devices added in between, so a computer that cannot be
 * asked for one thread keeps it, in the group and in sight.
 */
export async function ungroupThreadGroup(group: MergedGroup): Promise<boolean> {
  const state = getState();
  const machines = memberMachines(group, state);
  const cutoffs = new Map(machines.map((key) => [key, newestJoin(group, key, state)]));
  const arriving = new Map(
    machines.map((key) => [
      key,
      group.members
        .filter(
          (member) =>
            machineOfRow(member.thread_id, state.focus) === key &&
            !isSameJoin(member.group, listedGroup(key, member, state)),
        )
        .map((member) => ({
          threadId: threadTarget(member.thread_id, state).threadId,
          before: listedGroup(key, member, state),
        })),
    ]),
  );
  /** Read when it is needed: the computer may have come back with another version. */
  const takesOne = (key: MachineKey) => sliceIn(key, getState())?.ungroupMembers === true;
  /** When a member that was arriving at the press joined, once its row says so. */
  const listedSince = (key: MachineKey, { threadId, before }: Arriving): string | null => {
    const listed = sliceIn(key, getState())?.threads[threadId]?.group;
    return listed?.id === group.id && !isSameJoin(listed, before) ? listed.joined_at : null;
  };
  /** By when, on each computer's clock, the joins before this press had been answered. */
  const answeredBy = new Map<MachineKey, string>();
  const byNow = (key: MachineKey): string => {
    const known = answeredBy.get(key);
    if (known) return known;
    const now = clientFor(key)?.toDaemonClock?.(Date.now()) ?? Date.now();
    const at = new Date(now + CLOCK_SLACK_MS).toISOString();
    answeredBy.set(key, at);
    return at;
  };
  /** The members that turned out to be in the group, by computer. */
  const arrived = new Map<MachineKey, UngroupMember[]>();
  return eachComputer(
    group,
    null,
    machines,
    (machine) => {
      const joinedBefore = cutoffs.get(machine);
      const members = [...(arrived.get(machine) ?? [])];
      // One that was not asked for yet: by its own join where its row says it by now,
      // else by the time its join was answered. Not in this group, it is left alone.
      for (const member of arriving.get(machine) ?? []) {
        if (members.some((one) => one.threadId === member.threadId)) continue;
        const joinedBefore = listedSince(machine, member) ?? byNow(machine);
        members.push({ threadId: member.threadId, joinedBefore });
      }
      if (!joinedBefore && members.length === 0) return null;
      return {
        kind: "ungroup",
        machine,
        groupId: group.id,
        joinedBefore: joinedBefore ?? NOBODY_YET,
        ...(members.length > 0 ? { members } : {}),
      };
    },
    async (key) => {
      const client = clientFor(key);
      // Now, before a request that may take long: nothing that joins later is meant.
      byNow(key);
      const joinedBefore = cutoffs.get(key);
      if (joinedBefore) {
        await client?.request({
          type: "ungroup_threads",
          group_id: group.id,
          joined_before: joinedBefore,
        });
      }
      for (const member of takesOne(key) ? (arriving.get(key) ?? []) : []) {
        const { threadId } = member;
        // Not one whose join was refused: it may still be in another group.
        const joined = taken.get(lineOf(key, threadId)) === group.id;
        const at =
          listedSince(key, member) ?? (joined ? await askJoinedAt(key, threadId, group.id) : null);
        if (at === null) continue;
        arrived.set(key, [...(arrived.get(key) ?? []), { threadId, joinedBefore: at }]);
        await client?.request({
          type: "ungroup_threads",
          group_id: group.id,
          joined_before: at,
          thread_ids: [threadId],
        });
        setBounded(taken, lineOf(key, threadId), null, TAKEN_MAX);
      }
      return true;
    },
    i18n.t("sidebar:groups.toasts.ungroupFailed"),
    (key, member) =>
      !takesOne(key) &&
      (arriving.get(key) ?? []).some(
        ({ threadId }) => threadId === threadTarget(member.thread_id, state).threadId,
      ),
  );
}

/**
 * Pins every row under a heading that is not pinned yet, or unpins every
 * pinned one. Each row changes on its own computer, by that computer's own
 * id, both read before anything is sent, so the computer in front can
 * change meanwhile. A computer that is not online, or that refused, is asked
 * again when it is back, while the row is still in the group (ADR-145).
 *
 * An unpin offers one Undo for the whole operation: it pins back the rows
 * already unpinned, and cancels each unpin still waiting for its computer
 * (or, once that one was sent, pins the row back there too).
 */
export async function pinThreadGroup(
  group: MergedGroup,
  rows: readonly ThreadSummary[],
  pin: boolean,
): Promise<boolean> {
  const state = getState();
  const pressedAt = Date.now();
  const press = undoPress();
  // What a press on a row has replaced no longer counts as waiting.
  livePending();
  const now: Array<{ id: string; write: PinWrite }> = [];
  const waiting: UndoEntry[] = [];
  const wait = (id: string, write: PinWrite, entry: string) => {
    if (!pin) waiting.push(pendingUnpinUndo(id, write, entry, press));
  };
  // The heading's own rows, plus a member elsewhere only when a write of the
  // other way is queued or on its way for it: pinning wakes a snoozed thread
  // and reopens a settled one, so a member with nothing queued stays put.
  const targets = [...rows];
  for (const member of group.members) {
    if (
      opposingPinWrite(member, pin, state) &&
      !targets.some((row) => row.thread_id === member.thread_id)
    ) {
      targets.push(member);
    }
  }
  for (const row of targets) {
    if (moveClosed(row)) continue;
    const { key, threadId } = threadTarget(row.thread_id, state);
    if (key === null) continue;
    const id = scopedThreadId(key, threadId);
    const write: PinWrite = { kind: "pin", machine: key, groupId: group.id, threadId, pin };
    const place = slot(write);
    const flying = busy.get(place);
    const latest = pending.get(place);
    const queued = latest?.kind === "pin" && latest.id !== flying?.id ? latest : null;
    if (queued) {
      // What the computer is left with if the unsent write never goes: the
      // write on its way there, or the row as listed.
      const base = flying?.kind === "pin" ? flying.pin : row.pinned;
      if (base === pin) {
        // The new write cancels the unsent one; that computer receives nothing.
        acknowledge(queued.id);
        if (!pin) waiting.push(restoreUndo(id, queued));
        continue;
      }
    } else if (flying) {
      if ((flying.kind === "pin" ? flying.pin : row.pinned) === pin) continue;
      // A reversal of a write on its way waits for its answer, then goes.
      wait(id, write, remember(write));
      continue;
    } else if (row.pinned === pin) {
      continue;
    }
    if (reachable(key, state) && !busy.has(place)) now.push({ id, write });
    else wait(id, write, remember(write));
  }
  let done: Set<string>;
  let undos: UndoEntry[] = [];
  if (pin) {
    done = await pinThreadsQuietly(now.map(({ id }) => id));
  } else {
    ({ unpinned: done, undos } = await unpinThreadsQuietly(now.map(({ id }) => id)));
  }
  let ok = true;
  for (const { id, write } of now) {
    if (done.has(id)) {
      forget(write, pressedAt);
      continue;
    }
    ok = false;
    const entry = rememberFailed(write, pressedAt);
    if (entry !== null) wait(id, write, entry);
  }
  if (!pin) showUndoNotices([...undos, ...waiting]);
  return ok;
}

type PinWrite = Extract<PendingWrite, { kind: "pin" }>;

/**
 * The Undo for one unpin still waiting for its computer: claimed by the
 * thread's computer-scoped id, so pinning it again from its row replaces
 * it. An unpin not sent yet is cancelled, and that computer never receives
 * it; one already sent (or on its way) is followed by a pin, sent once that
 * computer has listed the thread still in the group.
 */
function pendingUnpinUndo(id: string, write: PinWrite, entry: string, press: UndoPress): UndoEntry {
  return {
    action: "unpinned",
    claim: claimThreadUndo("pin", id, press),
    undo: async () => {
      if (busy.get(slot(write))?.id !== entry && acknowledge(entry)) return true;
      remember({ ...write, pin: true });
      syncThreadGroups();
      return true;
    },
  };
}

/**
 * The Undo for an unsent pin that an unpin cancelled before its computer
 * received it: the pin is queued again.
 */
function restoreUndo(id: string, entry: Stored): UndoEntry {
  const { id: _id, at: _at, behind: _behind, ...write } = entry;
  return {
    action: "unpinned",
    claim: claimThreadUndo("pin", id),
    undo: async () => {
      remember(write as PendingWrite);
      syncThreadGroups();
      return true;
    },
  };
}

/**
 * Whether a member ends up pinned: its newest queued pin or unpin (sent or
 * not) when there is one, its row otherwise.
 */
function intendedPin(row: ThreadSummary, state: AppState): boolean {
  const { key, threadId } = threadTarget(row.thread_id, state);
  if (key === null) return row.pinned;
  const entry = pending.get(slotOf("pin", keptDataTarget(key), threadId));
  return entry?.kind === "pin" ? entry.pin : row.pinned;
}

/**
 * Whether a pin or unpin the other way than `pin` is queued, or on its way,
 * for a member on its computer.
 */
function opposingPinWrite(row: ThreadSummary, pin: boolean, state: AppState): boolean {
  const { key, threadId } = threadTarget(row.thread_id, state);
  if (key === null) return false;
  const place = slotOf("pin", keptDataTarget(key), threadId);
  return [pending.get(place), busy.get(place)].some(
    (entry) => entry?.kind === "pin" && entry.pin !== pin,
  );
}

/**
 * The members **Unpin group** unpins: every pinned one, snoozed ones too, as
 * in T3, and every one a queued pin would still pin on its computer.
 */
export function pinnedMembers(group: MergedGroup, state: AppState = getState()): ThreadSummary[] {
  return group.members.filter((member) => intendedPin(member, state));
}

/** **Unpin group**, once confirmed or with no confirmation asked. */
export function unpinThreadGroup(group: MergedGroup): Promise<boolean> {
  return pinThreadGroup(group, pinnedMembers(group), false);
}

/**
 * **Unpin group** from a menu or the palette: with "Confirm before
 * unpinning" on, it asks once for the whole group first. Both ways unpin
 * the same members (`pinnedMembers`).
 */
export function requestUnpinGroup(group: MergedGroup): void {
  if (getThreadSettings().confirmUnpin) {
    openGroupUnpin(group.id);
    return;
  }
  void unpinThreadGroup(group);
}

/** Turns Thread groups on or off on the computer in front, and nothing else. */
export async function setThreadGroupsOn(enabled: boolean): Promise<boolean> {
  const key = getState().focus;
  const client = clientFor(key);
  if (!client) return false;
  try {
    const response = await client.request({ type: "set_thread_groups_enabled", enabled });
    const saved =
      response.type === "thread_lifecycle_settings"
        ? (response.settings.thread_groups ?? enabled)
        : enabled;
    // The answer belongs to the computer that was asked, whichever is in
    // front by now; its broadcast says the same a moment later.
    patchMachine(key, (slice) =>
      slice.threadGroups === null || slice.threadGroups === saved ? null : { threadGroups: saved },
    );
    return true;
  } catch (error) {
    // Settings is a lazy namespace; it is already in when Labs asks, and
    // this keeps the sidebar's startup code from reading it (docs/performance.md).
    failed(await translateNamespace("settings", "labs.threadGroupsFailed"), error);
    return false;
  }
}

/**
 * **New thread in group**: a draft in the project of the group's newest
 * member on a computer that lists groups; it joins the group when it starts.
 */
export function startThreadInGroup(group: MergedGroup): boolean {
  const state = getState();
  const lead = [...group.members].reverse().find((member) => {
    const key = machineOfRow(member.thread_id, state.focus);
    return groupsOnMachine(key, state) && sliceIn(key, state)?.connection.status === "online";
  });
  if (!lead) {
    pushToast({ variant: "error", title: i18n.t("sidebar:groups.toasts.noComputer") });
    return false;
  }
  const key = machineOfRow(lead.thread_id, state.focus);
  if (key === null) return false;
  const { threadId } = threadTarget(lead.thread_id, state);
  const own = sliceIn(key, state)?.threads[threadId] ?? lead;
  return openNewThreadOn(
    own.chat
      ? { machine: key, host: own.host }
      : { machine: key, host: own.host, workspace: own.project_path ?? own.workspace_path },
    { group: asGroup(group) },
  );
}

/**
 * Whether the computer a draft is for lists groups. With no computer in
 * front (one computer, before any machine key), the store's own switch.
 */
export function groupsOnDraft(
  machine: MachineKey | undefined,
  state: AppState = getState(),
): boolean {
  if (machine === undefined || state.focus === null) return state.threadGroups === true;
  return groupsOnMachine(machine, state);
}

/**
 * The group a draft would join, whether or not its computer lists groups
 * now: the one it was opened in, or carried from another computer that
 * did; none once the person took it out.
 */
export function draftGroupOf(preset: NewThreadTarget | null): ThreadGroup | null {
  if (!preset || draftGroupDropped(preset)) return null;
  return preset.group ?? preset.groupSkipped ?? null;
}

/**
 * What the open draft takes along when it moves to another computer or
 * project (ADR-145): its group, where that computer lists groups; where it
 * does not (switched off, or a daemon from before them), the group only as
 * the note that it starts outside it, so a move back joins again.
 */
export function draftGroupTo(
  machine: MachineKey | undefined,
  state: AppState = getState(),
  group: ThreadGroup | null = openDraftGroup(state),
): Pick<NewThreadTarget, "group" | "groupSkipped"> {
  if (!group) return {};
  return groupsOnDraft(machine, state) ? { group } : { groupSkipped: group };
}

/** The group the open draft would join; none with no draft open. */
function openDraftGroup(state: AppState): ThreadGroup | null {
  return state.ui.newThreadOpen ? draftGroupOf(state.ui.newThreadPreset) : null;
}

/**
 * Moves the open draft to another computer, project or a chat (or opens one
 * from the chooser when none is open). Every such move in the new-thread
 * screen goes through here, `moveDraftToChat` or `moveDraftAfterAdd`, so
 * none leaves the draft's group behind (ADR-145); a draft the person took
 * out of its group stays out. The group is not the caller's to pass.
 */
export function moveDraftTo(
  place: NewThreadPlace,
  extra: Pick<NewThreadTarget, "places" | "project" | "carry"> = {},
): boolean {
  return moveDraftWith(place, extra, openDraftGroup(getState()));
}

function moveDraftWith(
  place: NewThreadPlace,
  extra: Pick<NewThreadTarget, "places" | "project" | "carry">,
  group: ThreadGroup | null,
): boolean {
  return openNewThreadOn(place, { ...extra, ...draftGroupTo(place.machine, getState(), group) });
}

/**
 * "Add project…" from a draft: the move to the project it adds, decided
 * now and made when the Add project dialog closes (`closeAddProject`). The
 * draft may be closed or parked by then, so it takes along the group it has
 * now, or none once the person took it out (ADR-145).
 */
export function moveDraftAfterAdd(): ContinueInto {
  const state = getState();
  const group = openDraftGroup(state);
  return ({ host, workspace, machine }) =>
    moveDraftWith(
      // Before any computer is in front, the one computer is the local one.
      { machine: machine ?? getState().focus ?? LOCAL_MACHINE, host, workspace },
      {},
      group,
    );
}

/** A new chat on the computer new threads start on, taking the open draft's group along. */
export function moveDraftToChat(): boolean {
  return openNewChat(draftGroupTo);
}

// ---------------------------------------------------------------------------
// What this device remembers
// ---------------------------------------------------------------------------

const CLOSED_KEY = "rein.threadGroups.closed";
/** Each pending write is saved under this prefix and its slot. */
const PENDING_PREFIX = "rein.threadGroups.pending:";
/** A write still waiting after this long is dropped: its thread is likely gone. */
const PENDING_TTL_MS = 30 * 24 * 60 * 60 * 1000;

/**
 * A group write a computer has not taken yet (ADR-145), kept on this
 * device until that computer answers it. `machine` and `threadId` are that
 * computer's key and its own id for the thread, never a merged-list id.
 */
export type PendingWrite =
  | { kind: "rename"; machine: MachineKey; group: ThreadGroup }
  | {
      kind: "ungroup";
      machine: MachineKey;
      groupId: string;
      joinedBefore: string;
      /** Threads that joined after `joinedBefore` and leave too, each by its own join. */
      members?: UngroupMember[];
    }
  | { kind: "pin"; machine: MachineKey; groupId: string; threadId: ThreadId; pin: boolean };

/** A member whose join was on its way at the press, and the group its computer listed then. */
type Arriving = { threadId: ThreadId; before: ThreadSummary["group"] };
type UngroupMember = { threadId: ThreadId; joinedBefore: string };
/**
 * The cutoff of an ungroup that is only for `members`. A build from before those
 * sends the cutoff alone, which must then take out nobody.
 */
const NOBODY_YET = "1970-01-01T00:00:00.000Z";
/** How far off a computer's clock may be read, by the time its hello took to come. */
const CLOCK_SLACK_MS = 5_000;

/**
 * `behind`: queued while an earlier write in its slot was on its way, so it
 * goes after that one's answer, whatever the row still lists. `target`: whose it
 * is (`keptDataTarget`), since `machine` is the same for the computer paired in
 * that one's place; missing on an entry of an older build (`isForItsComputer`).
 */
type Stored = PendingWrite & { id: string; at: number; behind?: boolean; target?: string };

const inFlight = new Set<string>();
/** The queued write on its way to its computer, by slot; one at a time per slot. */
const busy = new Map<string, Stored>();
/** A request that failed waits this long before the next try, so a refusal never loops. */
const RETRY_MS = 15_000;
/** When each paused request may go again, by its send key. */
const retryAt = new Map<string, number>();

/** Saves `value`; answers whether it was saved. */
function writeJson(key: string, value: unknown): boolean {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch {
    return false;
  }
}

let closed = new Set<string>(textsIn(readKey(CLOSED_KEY) ?? null));
const closedListeners = new Set<() => void>();

/** Opens or closes a group's heading on this device. */
export function toggleGroup(id: string): void {
  closed = new Set(closed);
  if (closed.has(id)) closed.delete(id);
  else closed.add(id);
  const isClosed = closed.has(id);
  // A locked-down webview keeps it for this session only.
  changeKey(CLOSED_KEY, (stored) => {
    const others = textsIn(stored).filter((each) => each !== id);
    return JSON.stringify(isClosed ? [...others, id] : others);
  });
  for (const listener of [...closedListeners]) listener();
}

/** The groups this device has closed. */
export function useClosedGroups(): ReadonlySet<string> {
  return useSyncExternalStore(
    (listener) => {
      closedListeners.add(listener);
      return () => closedListeners.delete(listener);
    },
    () => closed,
    () => closed,
  );
}

/** The groups this device has closed, outside React. */
export function closedGroups(): ReadonlySet<string> {
  return closed;
}

/** Re-reads storage; tests use it after seeding `localStorage`. */
export function reloadClosedGroups(): void {
  closed = new Set(textsIn(readKey(CLOSED_KEY) ?? null));
  for (const listener of [...closedListeners]) listener();
}

/**
 * What a pending write replaces: one per computer and group, or per thread for a
 * pin. By what the computer's data is kept under, so that one paired in another's
 * place never replaces what waits for that other.
 */
function slot(write: PendingWrite, target: string = keptDataTarget(write.machine)): string {
  if (write.kind === "pin") return slotOf(write.kind, target, write.threadId);
  return slotOf(write.kind, target, write.kind === "rename" ? write.group.id : write.groupId);
}

/** The slot by its parts, for whoever looks for a write without having one. */
function slotOf(kind: PendingWrite["kind"], target: string, about: string): string {
  return `${kind}:${target}:${about}`;
}

/**
 * Whether the computer now behind an entry's key is the one it was made for. An
 * older build's entry does not say. Its key does, for every computer but the
 * `local` one: that is this device's own daemon, or whichever is paired. For a
 * pairing it is held back: it is not sent, and goes when it is too old like any other.
 */
function isForItsComputer({ machine, target }: Stored): boolean {
  if (target !== undefined) return target === keptDataTarget(machine);
  return machine !== LOCAL_MACHINE || (hasLocalDaemon() && keptDataTarget(machine) === machine);
}

function fresh(entry: Stored, now = Date.now()): boolean {
  return now - entry.at < PENDING_TTL_MS;
}

function parseEntry(raw: string | null): Stored | null {
  if (!raw) return null;
  try {
    const entry = JSON.parse(raw) as Stored;
    return entry && typeof entry.id === "string" && typeof entry.at === "number" ? entry : null;
  } catch {
    return null;
  }
}

/** Every saved entry by its slot, or `null` when this device's storage cannot be read. */
function storedEntries(): Map<string, Stored> | null {
  try {
    const storage = window.localStorage;
    const found: Array<[string, Stored]> = [];
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (!key?.startsWith(PENDING_PREFIX)) continue;
      const entry = parseEntry(storage.getItem(key));
      if (entry) found.push([key.slice(PENDING_PREFIX.length), entry]);
    }
    found.sort((a, b) => a[1].at - b[1].at);
    return new Map(found);
  } catch {
    return null;
  }
}

function storedAt(key: string): Stored | null {
  try {
    return parseEntry(window.localStorage.getItem(PENDING_PREFIX + key));
  } catch {
    return null;
  }
}

/**
 * The queue (ADR-145), by slot. It lives in memory first, so a write this
 * device could not save still reaches its computer in this session, and
 * each entry is saved under a key of its own (its computer and slot), so
 * windows and tabs that share this device's storage never overwrite one
 * another's entries: a save writes one entry, and a removal removes only an
 * entry this window holds, by its id.
 */
let pending = new Map<string, Stored>();
/** Ids of entries this window could not save; they stay in memory only. */
const unsaved = new Set<string>();
let pendingSerial = 0;
let unsavedWarned = false;

function warnUnsaved(): void {
  if (unsavedWarned) return;
  unsavedWarned = true;
  pushToast({
    variant: "error",
    title: i18n.t("sidebar:groups.toasts.notSaved"),
    description: i18n.t("sidebar:groups.toasts.notSavedHow"),
  });
}

/** An entry left the queue: its retry pause goes with it. */
function released(entry: Stored): void {
  unsaved.delete(entry.id);
  retryAt.delete(`pending:${entry.id}`);
}

/**
 * Takes in what other windows saved or removed (on load and on each
 * `storage` event): storage is the queue, plus what this window could not
 * save, unless storage holds a newer write in that slot.
 */
function reconcile(): void {
  const stored = storedEntries();
  if (stored === null) return;
  const now = Date.now();
  const next = new Map<string, Stored>();
  for (const [key, entry] of stored) {
    if (fresh(entry, now)) next.set(key, entry);
    else removeStored(key, entry.id);
  }
  for (const [key, entry] of pending) {
    if (!unsaved.has(entry.id) || !fresh(entry, now)) continue;
    const other = next.get(key);
    if (!other || other.at < entry.at) next.set(key, entry);
  }
  for (const [key, entry] of pending) if (next.get(key)?.id !== entry.id) released(entry);
  pending = next;
}

function removeStored(key: string, id: string): void {
  if (storedAt(key)?.id !== id) return;
  try {
    window.localStorage.removeItem(PENDING_PREFIX + key);
  } catch {
    // A locked-down webview: nothing was saved there.
  }
}

/** Drops entry `id` from `key`, here and in storage, only if it is still that entry. */
function removeEntry(key: string, id: string): boolean {
  const entry = pending.get(key);
  removeStored(key, id);
  if (entry?.id !== id) return false;
  pending.delete(key);
  released(entry);
  return true;
}

function livePending(): Stored[] {
  const now = Date.now();
  for (const [key, entry] of [...pending]) {
    // What a press did on another computer says nothing about this entry.
    const isOver = isForItsComputer(entry) && replaced(entry, entry.at);
    if (!fresh(entry, now) || isOver) removeEntry(key, entry.id);
  }
  return [...pending.values()].filter(isForItsComputer);
}

/**
 * Keeps `write` until its computer answers it; answers its entry's id. `at` is
 * when it was pressed, so writes replace each other in the order of presses,
 * whenever a request turned out to have failed. `target` is whose it is, where
 * another computer may have taken that one's place since.
 */
function remember(
  write: PendingWrite,
  at: number = Date.now(),
  target: string = keptDataTarget(write.machine),
): string {
  const key = slot(write, target);
  pendingSerial += 1;
  const entry: Stored = {
    ...write,
    id: `${Date.now().toString(36)}.${Math.random().toString(36).slice(2, 8)}.${pendingSerial}`,
    at,
    target,
    ...(busy.has(key) ? { behind: true } : {}),
  };
  const previous = pending.get(key);
  if (previous) {
    pending.delete(key);
    released(previous);
  }
  pending.set(key, entry);
  if (!writeJson(PENDING_PREFIX + key, entry)) {
    unsaved.add(entry.id);
    warnUnsaved();
  }
  return entry.id;
}

/**
 * Whether a thread's computer has since taken a pin, unpin or settle pressed on
 * this device after `write`: a group's older one would only take that back.
 */
function replaced(write: PendingWrite, pressedAt: number): boolean {
  if (write.kind !== "pin") return false;
  const placed = pinPlacedAt(lineOf(write.machine, write.threadId));
  return placed !== null && placed >= pressedAt;
}

/**
 * Keeps a write whose request failed, and tries it again after a pause; answers
 * its id, or null when a later press has already replaced it.
 */
function rememberFailed(
  write: PendingWrite,
  pressedAt: number,
  target: string = keptDataTarget(write.machine),
): string | null {
  const key = slot(write, target);
  if ((pending.get(key)?.at ?? 0) > pressedAt || replaced(write, pressedAt)) return null;
  const id = remember(write, pressedAt, target);
  const at = Date.now() + RETRY_MS;
  retryAt.set(`pending:${id}`, at);
  armRetry(at);
  return id;
}

/**
 * Drops what waits in `write`'s place once its computer took a write pressed at
 * `pressedAt`, unless what waits was pressed after that.
 */
function forget(
  write: PendingWrite,
  pressedAt: number,
  target: string = keptDataTarget(write.machine),
): void {
  const key = slot(write, target);
  const entry = pending.get(key);
  if (entry && entry.at <= pressedAt) removeEntry(key, entry.id);
}

/** Drops one entry once its computer answered it, unless a newer one replaced it. */
function acknowledge(id: string): boolean {
  for (const [key, entry] of pending) if (entry.id === id) return removeEntry(key, id);
  return false;
}

/** The group writes still waiting for a computer; tests read it. */
export function pendingGroupWrites(): PendingWrite[] {
  return livePending().map(
    ({ id: _id, at: _at, target: _target, ...write }) => write as PendingWrite,
  );
}

/** How many retry pauses are held; tests read it. */
export function pendingRetries(): number {
  return retryAt.size;
}

reconcile();
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key !== null && !event.key.startsWith(PENDING_PREFIX)) return;
    reconcile();
    if (syncing) syncThreadGroups();
  });
}

// ---------------------------------------------------------------------------
// Catching a computer up
// ---------------------------------------------------------------------------

/**
 * Whether a computer's current connection has delivered its list (ADR-145):
 * read after it came online, or a resume whose replay finished, and not the
 * saved copy. Until then its rows are the previous connection's, and a
 * write checked against them could be stale.
 */
function listedNow(key: MachineKey, state: AppState): boolean {
  const slice = sliceIn(key, state);
  if (slice?.connection.status !== "online") return false;
  if (slice.loadingThreads || slice.savedData !== null) return false;
  const since = slice.connection.lastConnectedAt;
  return since !== null && slice.lastSyncAt !== null && slice.lastSyncAt >= since;
}

/**
 * Brings every connected computer up to date with the groups (ADR-145):
 * a computer that missed a rename gets the newest name, and every group
 * write this device could not deliver (a rename, an ungroup for the members
 * it had then, a pin or unpin) is sent once that computer's current
 * connection has delivered its list, and kept until it answers. Runs on
 * every list and connection change and when a retry is due; each request is
 * sent once at a time, and the daemon checks each one under the thread's
 * lock, so a repeat is harmless.
 */
export function syncThreadGroups(state: AppState = getState()): void {
  // A pause that has run out holds nothing back; it goes, so none is kept for good.
  const now = Date.now();
  for (const [key, at] of retryAt) if (at <= now) retryAt.delete(key);
  const machines = machinesIn(state).filter(
    (key) => groupsOnMachine(key, state) && listedNow(key, state),
  );
  if (machines.length === 0) return;
  const rows: Array<{ machine: MachineKey; thread: ThreadSummary }> = [];
  for (const machine of machines) {
    for (const thread of Object.values(sliceIn(machine, state)?.threads ?? {})) {
      rows.push({ machine, thread });
    }
  }
  const groups = mergeGroups(
    rows.map((row) => row.thread),
    () => true,
  );
  for (const { machine, group } of staleGroupNames(rows, groups)) {
    send(`rename:${machine}:${group.id}:${group.named_at}:${group.name}`, machine, [
      { type: "rename_thread_group", group },
    ]);
  }
  for (const entry of livePending()) {
    if (!machines.includes(entry.machine)) continue;
    const place = slot(entry);
    // A write queued behind one on its way waits for that one's answer.
    const ahead = busy.get(place);
    if (ahead && ahead.id !== entry.id) continue;
    const requests = replay(entry, sliceIn(entry.machine, state));
    if (requests === "drop") acknowledge(entry.id);
    else {
      send(`pending:${entry.id}`, entry.machine, requests, () => acknowledge(entry.id), {
        place,
        entry,
      });
    }
  }
}

/**
 * What a pending write sends now that its computer's list is fresh: the
 * requests in order, or `"drop"` when it no longer applies. Each request carries a
 * condition the daemon checks under the thread's lock (the cutoff, the
 * newer name, the group a pinned thread must still be in); a pin whose row
 * already left the group, already has that pin, or is gone sends nothing.
 */
function replay(entry: Stored, slice: ReturnType<typeof sliceIn>): GroupRequest[] | "drop" {
  switch (entry.kind) {
    case "rename":
      return [{ type: "rename_thread_group", group: entry.group }];
    case "ungroup": {
      const upTo = (joined_before: string) =>
        ({ type: "ungroup_threads", group_id: entry.groupId, joined_before }) as const;
      // Never without the ids: an older daemon would take out the whole group.
      const members = slice?.ungroupMembers ? (entry.members ?? []) : [];
      return [
        ...(entry.joinedBefore === NOBODY_YET ? [] : [upTo(entry.joinedBefore)]),
        ...members.map((member) => ({
          ...upTo(member.joinedBefore),
          thread_ids: [member.threadId],
        })),
      ];
    }
    case "pin": {
      const row = slice?.threads[entry.threadId];
      // A write queued behind another goes even while the row still lists
      // the state from before that one's answer.
      if (!row || row.group?.id !== entry.groupId) return "drop";
      if (!entry.behind && row.pinned === entry.pin) return "drop";
      return [
        {
          type: "pin_group_member",
          thread_id: entry.threadId,
          group_id: entry.groupId,
          pinned: entry.pin,
        },
      ];
    }
  }
}

type GroupRequest =
  | { type: "rename_thread_group"; group: ThreadGroup }
  | {
      type: "ungroup_threads";
      group_id: string;
      joined_before: string;
      thread_ids?: ThreadId[];
    }
  | { type: "pin_group_member"; thread_id: ThreadId; group_id: string; pinned: boolean };

function send(
  key: string,
  machine: MachineKey,
  requests: readonly GroupRequest[],
  answered?: () => void,
  queued?: { place: string; entry: Stored },
): void {
  if (inFlight.has(key)) return;
  const due = retryAt.get(key) ?? 0;
  if (due > Date.now()) {
    armRetry(due);
    return;
  }
  const client = clientFor(machine);
  if (!client) return;
  inFlight.add(key);
  if (queued) busy.set(queued.place, queued.entry);
  const ask = async () => {
    for (const request of requests) await client.request(request);
  };
  // A pin or unpin that waited here must not undo one pressed since: it takes
  // its place behind that, and goes only if it was not replaced meanwhile.
  const entry = queued?.entry;
  const sent: Promise<unknown> =
    queued && entry?.kind === "pin"
      ? inThreadTurn([lineOf(machine, entry.threadId)], async () => {
          if (pending.get(queued.place)?.id === entry.id && !replaced(entry, entry.at)) await ask();
        })
      : ask();
  void sent
    .then(() => {
      retryAt.delete(key);
      answered?.();
    })
    .catch(() => {
      // Still pending: the retry timer, or a list or connection change
      // after the pause, tries again.
      const at = Date.now() + RETRY_MS;
      retryAt.set(key, at);
      armRetry(at);
    })
    .finally(() => {
      inFlight.delete(key);
      if (!queued || busy.get(queued.place)?.id !== queued.entry.id) return;
      busy.delete(queued.place);
      // A write queued behind this one goes now.
      const next = pending.get(queued.place);
      if (next && next.id !== queued.entry.id) syncThreadGroups();
    });
}

let syncing: (() => void) | null = null;
let retryTimer: ReturnType<typeof setTimeout> | null = null;
let retryDue = Number.POSITIVE_INFINITY;

/**
 * Runs the sync again at `at`, while it is running: a failed write is tried
 * again even when nothing else changes. One timer, at the earliest time due;
 * when it fires, the sync checks again which computers are reachable.
 */
function armRetry(at: number): void {
  if (!syncing || (retryTimer !== null && retryDue <= at)) return;
  if (retryTimer !== null) clearTimeout(retryTimer);
  retryDue = at;
  retryTimer = setTimeout(
    () => {
      retryTimer = null;
      retryDue = Number.POSITIVE_INFINITY;
      syncThreadGroups();
    },
    Math.max(0, at - Date.now()),
  );
}

/** Starts catching computers up as their lists change; returns the stop. */
export function startThreadGroupSync(): () => void {
  if (syncing) return syncing;
  let scheduled = false;
  let last: unknown = null;
  const unsubscribe = store.subscribe(() => {
    const state = getState();
    const marker = `${switchesKey(state)}|${machinesIn(state)
      .map((key) => {
        const slice = sliceIn(key, state);
        return `${slice?.connection.status}:${listedNow(key, state)}`;
      })
      .join(",")}`;
    const threads = [
      state.threads,
      ...Object.values(state.elsewhere).map((slice) => slice.threads),
    ];
    const next = { marker, threads };
    if (
      last !== null &&
      (last as typeof next).marker === marker &&
      (last as typeof next).threads.length === threads.length &&
      (last as typeof next).threads.every((value, index) => value === threads[index])
    ) {
      return;
    }
    last = next;
    if (scheduled) return;
    scheduled = true;
    queueMicrotask(() => {
      scheduled = false;
      if (syncing) syncThreadGroups();
    });
  });
  syncing = () => {
    unsubscribe();
    if (retryTimer !== null) clearTimeout(retryTimer);
    retryTimer = null;
    retryDue = Number.POSITIVE_INFINITY;
    syncing = null;
  };
  // Whatever is already listed catches up now, not at the next change.
  syncThreadGroups();
  return syncing;
}

/** Whether a thread (merged-list id) is in a group its computer lists. */
export function groupOfRow(id: string, state: AppState = getState()): string | null {
  const key = machineOfRow(id, state.focus);
  if (!groupsOnMachine(key, state)) return null;
  const { threadId } = threadTarget(id, state);
  const slice = sliceIn(key, state);
  return (slice && shownThread(slice, threadId))?.group?.id ?? null;
}

/** A group as every connected computer's rows make it up now, outside React. */
export function groupById(id: string, state: AppState = getState()): MergedGroup | undefined {
  return mergeGroups(Object.values(mergedRows(state).threads), groupsOnFor(state)).get(id);
}

/** Whether every row of a group is settled (it hides from the lists of groups). */
export function allSettled(group: MergedGroup): boolean {
  return group.members.every(isSettled);
}

export type { ThreadId };
