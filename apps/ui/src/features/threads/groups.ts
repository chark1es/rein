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

import type { ThreadGroup, ThreadId, ThreadSummary } from "@/gen";
import { useInboxInput } from "@/hooks/use-inbox-input";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { isSettled } from "@/lib/inbox";
import {
  type AppState,
  clientFor,
  getState,
  openNewThreadOn,
  pinThread,
  store,
  threadTarget,
  unpinThread,
  useApp,
} from "@/lib/store/appStore";
import { type MachineKey, machineOfRow, mergedRows } from "@/lib/store/machines";
import {
  asGroup,
  type InGroups,
  type MergedGroup,
  mergeGroups,
  newGroup,
  staleGroupNames,
} from "@/lib/threadGroups";
import { pushToast } from "@/lib/toast";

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

/** Puts threads (merged-list ids) in `group`, or takes them out with `null`. */
export async function setThreadsGroup(
  ids: readonly string[],
  group: ThreadGroup | null,
): Promise<boolean> {
  let ok = true;
  for (const id of ids) {
    const { threadId, client } = threadTarget(id);
    if (!client) {
      ok = false;
      continue;
    }
    try {
      await client.request({ type: "set_thread_group", thread_id: threadId, group });
    } catch (error) {
      ok = false;
      failed(
        i18n.t(group ? "sidebar:groups.toasts.joinFailed" : "sidebar:groups.toasts.leaveFailed"),
        error,
      );
      break;
    }
  }
  return ok;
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
 * Renames a group on every computer with a member. A computer that cannot
 * be reached keeps the old name until it is back: the newer name reaches it
 * then (`syncThreadGroups`).
 */
export async function renameThreadGroup(group: MergedGroup, name: string): Promise<boolean> {
  const renamed: ThreadGroup = { id: group.id, name, named_at: new Date().toISOString() };
  let ok = true;
  for (const key of memberMachines(group)) {
    const client = clientFor(key);
    if (!client) continue;
    try {
      await client.request({ type: "rename_thread_group", group: renamed });
    } catch (error) {
      ok = false;
      failed(i18n.t("sidebar:groups.toasts.renameFailed"), error);
      break;
    }
  }
  return ok;
}

/**
 * Takes every thread out of a group, on every computer with a member. A
 * computer this device cannot reach now is asked when it is back.
 */
export async function ungroupThreadGroup(group: MergedGroup): Promise<boolean> {
  const at = new Date().toISOString();
  let ok = true;
  for (const key of memberMachines(group)) {
    const client = clientFor(key);
    const online = sliceIn(key, getState())?.connection.status === "online";
    if (!client || !online) {
      rememberUngroup(key, group.id, at);
      continue;
    }
    try {
      await client.request({ type: "ungroup_threads", group_id: group.id });
    } catch (error) {
      ok = false;
      failed(i18n.t("sidebar:groups.toasts.ungroupFailed"), error);
      break;
    }
  }
  return ok;
}

/** Pins every row under a heading that is not pinned yet, or unpins every pinned one. */
export async function pinThreadGroup(rows: readonly ThreadSummary[], pin: boolean): Promise<void> {
  for (const row of rows) {
    if (row.pinned === pin) continue;
    if (pin) await pinThread(row.thread_id);
    else await unpinThread(row.thread_id);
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

// ---------------------------------------------------------------------------
// What this device remembers
// ---------------------------------------------------------------------------

const CLOSED_KEY = "rein.threadGroups.closed";
const PENDING_KEY = "rein.threadGroups.pendingUngroups";

type PendingUngroup = { machine: MachineKey; groupId: string; at: string };

function readJson<T>(key: string, fallback: T): T {
  try {
    const raw = window.localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

function writeJson(key: string, value: unknown): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // A locked-down webview keeps it for this session only.
  }
}

let closed = new Set<string>(readJson<string[]>(CLOSED_KEY, []));
const closedListeners = new Set<() => void>();

/** Opens or closes a group's heading on this device. */
export function toggleGroup(id: string): void {
  closed = new Set(closed);
  if (closed.has(id)) closed.delete(id);
  else closed.add(id);
  writeJson(CLOSED_KEY, [...closed]);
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
  closed = new Set(readJson<string[]>(CLOSED_KEY, []));
  for (const listener of [...closedListeners]) listener();
}

function rememberUngroup(machine: MachineKey, groupId: string, at: string): void {
  const pending = readJson<PendingUngroup[]>(PENDING_KEY, []).filter(
    (entry) => !(entry.machine === machine && entry.groupId === groupId),
  );
  pending.push({ machine, groupId, at });
  writeJson(PENDING_KEY, pending);
}

// ---------------------------------------------------------------------------
// Catching a computer up
// ---------------------------------------------------------------------------

const inFlight = new Set<string>();

/**
 * Brings every connected computer up to date with the groups (ADR-145):
 * a computer that missed a rename gets the newest name, and an ungroup this
 * device could not deliver is sent once the computer is back, to the
 * members that joined before it. Runs on every list change; each request is
 * sent once at a time, and the daemon ignores a repeat.
 */
export function syncThreadGroups(state: AppState = getState()): void {
  const machines = machinesIn(state).filter(
    (key) => groupsOnMachine(key, state) && sliceIn(key, state)?.connection.status === "online",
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
    send(`rename:${machine}:${group.id}:${group.named_at}:${group.name}`, machine, {
      type: "rename_thread_group",
      group,
    });
  }
  const pending = readJson<PendingUngroup[]>(PENDING_KEY, []);
  if (pending.length === 0) return;
  const left = pending.filter((entry) => {
    if (!machines.includes(entry.machine)) return true;
    const stale = rows.some(
      ({ machine, thread }) =>
        machine === entry.machine &&
        thread.group?.id === entry.groupId &&
        Date.parse(thread.group.joined_at) <= Date.parse(entry.at),
    );
    if (stale) {
      send(`ungroup:${entry.machine}:${entry.groupId}`, entry.machine, {
        type: "ungroup_threads",
        group_id: entry.groupId,
      });
    }
    return false;
  });
  if (left.length !== pending.length) writeJson(PENDING_KEY, left);
}

function send(
  key: string,
  machine: MachineKey,
  request:
    | { type: "rename_thread_group"; group: ThreadGroup }
    | { type: "ungroup_threads"; group_id: string },
): void {
  if (inFlight.has(key)) return;
  const client = clientFor(machine);
  if (!client) return;
  inFlight.add(key);
  void client
    .request(request)
    .catch(() => {
      // The next list change tries again.
    })
    .finally(() => inFlight.delete(key));
}

let syncing: (() => void) | null = null;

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
        return `${slice?.connection.status}`;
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
      syncThreadGroups();
    });
  });
  syncing = () => {
    unsubscribe();
    syncing = null;
  };
  return syncing;
}

/** Whether a thread (merged-list id) is in a group its computer lists. */
export function groupOfRow(id: string, state: AppState = getState()): string | null {
  const key = machineOfRow(id, state.focus);
  if (!groupsOnMachine(key, state)) return null;
  const { threadId } = threadTarget(id, state);
  return sliceIn(key, state)?.threads[threadId]?.group?.id ?? null;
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
