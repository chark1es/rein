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
  patchMachine,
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
import { openGroupUnpin } from "./groupDialogs";
import { getThreadSettings } from "./settings";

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
 * failure does not stop the rest.
 */
export async function setThreadsGroup(
  ids: readonly string[],
  group: ThreadGroup | null,
): Promise<boolean> {
  let error: unknown = null;
  let ok = true;
  for (const id of ids) {
    const { key, threadId, client } = threadTarget(id);
    if (!client || !groupsOnMachine(key)) {
      ok = false;
      continue;
    }
    try {
      await client.request({ type: "set_thread_group", thread_id: threadId, group });
    } catch (caught) {
      ok = false;
      error ??= caught;
    }
  }
  if (error !== null) {
    failed(
      i18n.t(group ? "sidebar:groups.toasts.joinFailed" : "sidebar:groups.toasts.leaveFailed"),
      error,
    );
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
 * One group write on every computer it concerns (ADR-145): each online
 * computer is asked on its own, and a failure there never stops the next;
 * a computer that is not online, or whose request failed, is remembered as
 * pending and asked again once it is back (`syncThreadGroups`). A failure
 * raises one notice. Answers whether every online computer took it.
 */
async function eachComputer(
  machines: readonly MachineKey[],
  later: (key: MachineKey) => PendingWrite,
  send: (key: MachineKey) => Promise<boolean>,
  failure: string,
): Promise<boolean> {
  let error: unknown = null;
  let ok = true;
  for (const key of machines) {
    const write = later(key);
    if (!reachable(key)) {
      remember(write);
      continue;
    }
    try {
      if (await send(key)) {
        // Anything older still waiting for this computer is covered now.
        forget(write);
        continue;
      }
      ok = false;
    } catch (caught) {
      ok = false;
      error ??= caught;
    }
    remember(write);
  }
  if (error !== null) failed(failure, error);
  return ok;
}

/**
 * Renames a group on every computer with a member. A computer that cannot
 * be reached now takes the new name when it is back.
 */
export async function renameThreadGroup(group: MergedGroup, name: string): Promise<boolean> {
  const renamed: ThreadGroup = { id: group.id, name, named_at: new Date().toISOString() };
  return eachComputer(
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
 * The newest join time this device saw for a group's members on one
 * computer: an ungroup takes out those, and never a thread that joined on
 * that computer later (each join time is that computer's own clock).
 */
function newestJoin(group: MergedGroup, key: MachineKey, state: AppState): string | null {
  let newest: string | null = null;
  for (const member of group.members) {
    if (machineOfRow(member.thread_id, state.focus) !== key || !member.group) continue;
    const at = member.group.joined_at;
    if (newest === null || Date.parse(at) > Date.parse(newest)) newest = at;
  }
  return newest;
}

/**
 * Takes every thread out of a group, on every computer with a member. A
 * computer this device cannot reach now is asked when it is back, for the
 * members it had then.
 */
export async function ungroupThreadGroup(group: MergedGroup): Promise<boolean> {
  const state = getState();
  const machines = memberMachines(group, state);
  const cutoffs = new Map(machines.map((key) => [key, newestJoin(group, key, state)]));
  const request = (key: MachineKey) => {
    const joinedBefore = cutoffs.get(key);
    return {
      type: "ungroup_threads" as const,
      group_id: group.id,
      ...(joinedBefore ? { joined_before: joinedBefore } : {}),
    };
  };
  return eachComputer(
    machines,
    (machine) => ({
      kind: "ungroup",
      machine,
      groupId: group.id,
      joinedBefore: cutoffs.get(machine) ?? new Date().toISOString(),
    }),
    async (key) => {
      await clientFor(key)?.request(request(key));
      return true;
    },
    i18n.t("sidebar:groups.toasts.ungroupFailed"),
  );
}

/**
 * Pins every row under a heading that is not pinned yet, or unpins every
 * pinned one. Each row changes on its own computer; a computer that is not
 * online, or that refused, is asked again when it is back, while the row is
 * still in the group.
 */
export async function pinThreadGroup(
  group: MergedGroup,
  rows: readonly ThreadSummary[],
  pin: boolean,
): Promise<boolean> {
  const state = getState();
  let ok = true;
  for (const row of rows) {
    if (row.pinned === pin) continue;
    const { key, threadId } = threadTarget(row.thread_id, state);
    if (key === null) continue;
    const write: PendingWrite = { kind: "pin", machine: key, groupId: group.id, threadId, pin };
    if (!reachable(key)) {
      remember(write);
      continue;
    }
    const done = pin ? await pinThread(row.thread_id) : await unpinThread(row.thread_id);
    if (done) forget(write);
    else {
      ok = false;
      remember(write);
    }
  }
  return ok;
}

/**
 * **Unpin group** from a menu or the palette: with "Confirm before
 * unpinning" on, it asks once for the whole group first.
 */
export function requestUnpinGroup(group: MergedGroup, rows: readonly ThreadSummary[]): void {
  if (getThreadSettings().confirmUnpin) {
    openGroupUnpin(group.id);
    return;
  }
  void pinThreadGroup(group, rows, false);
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
    failed(i18n.t("settings:labs.threadGroupsFailed"), error);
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

// ---------------------------------------------------------------------------
// What this device remembers
// ---------------------------------------------------------------------------

const CLOSED_KEY = "rein.threadGroups.closed";
const PENDING_KEY = "rein.threadGroups.pending";
/** A write still waiting after this long is dropped: its thread is likely gone. */
const PENDING_TTL_MS = 30 * 24 * 60 * 60 * 1000;

/**
 * A group write a computer has not taken yet (ADR-145), kept on this
 * device until that computer answers it.
 */
export type PendingWrite =
  | { kind: "rename"; machine: MachineKey; group: ThreadGroup }
  | { kind: "ungroup"; machine: MachineKey; groupId: string; joinedBefore: string }
  | { kind: "pin"; machine: MachineKey; groupId: string; threadId: ThreadId; pin: boolean };

type Stored = PendingWrite & { id: string; at: number };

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

/** What a pending write replaces: one per computer and group, or per thread for a pin. */
function slot(write: PendingWrite): string {
  if (write.kind === "pin") return `pin:${write.machine}:${write.threadId}`;
  if (write.kind === "rename") return `rename:${write.machine}:${write.group.id}`;
  return `ungroup:${write.machine}:${write.groupId}`;
}

let pendingSerial = 0;

function readPending(): Stored[] {
  const now = Date.now();
  const all = readJson<Stored[]>(PENDING_KEY, []);
  return Array.isArray(all) ? all.filter((entry) => now - entry.at < PENDING_TTL_MS) : [];
}

function remember(write: PendingWrite): void {
  const key = slot(write);
  const pending = readPending().filter((entry) => slot(entry) !== key);
  pendingSerial += 1;
  pending.push({ ...write, id: `${Date.now().toString(36)}.${pendingSerial}`, at: Date.now() });
  writeJson(PENDING_KEY, pending);
}

/** Drops what is waiting in `write`'s place (a newer write reached the computer). */
function forget(write: PendingWrite): void {
  const key = slot(write);
  const pending = readPending();
  const left = pending.filter((entry) => slot(entry) !== key);
  if (left.length !== pending.length) writeJson(PENDING_KEY, left);
}

/** Drops one stored entry once its computer answered it, unless a newer one replaced it. */
function acknowledge(id: string): void {
  const pending = readPending();
  const left = pending.filter((entry) => entry.id !== id);
  if (left.length !== pending.length) writeJson(PENDING_KEY, left);
}

/** The group writes still waiting for a computer; tests read it. */
export function pendingGroupWrites(): PendingWrite[] {
  return readPending().map(({ id: _id, at: _at, ...write }) => write as PendingWrite);
}

// ---------------------------------------------------------------------------
// Catching a computer up
// ---------------------------------------------------------------------------

const inFlight = new Set<string>();
/** A request that failed waits this long before the next try, so a refusal never loops. */
const RETRY_MS = 15_000;
const retryAt = new Map<string, number>();

/**
 * Brings every connected computer up to date with the groups (ADR-145):
 * a computer that missed a rename gets the newest name, and every group
 * write this device could not deliver (a rename, an ungroup for the members
 * it had then, a pin or unpin) is sent once the computer is back, and kept
 * until it answers. Runs on every list and connection change; each request
 * is sent once at a time, and the daemon ignores a repeat.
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
  for (const entry of readPending()) {
    if (!machines.includes(entry.machine)) continue;
    const request = replay(entry, sliceIn(entry.machine, state)?.threads ?? {});
    if (request === "drop") acknowledge(entry.id);
    else if (request)
      send(`pending:${entry.id}`, entry.machine, request, () => acknowledge(entry.id));
  }
}

/**
 * What a pending write sends now that its computer is back: the request,
 * `"drop"` when it no longer applies, or `null` to wait (its row is not
 * listed yet). An ungroup and a rename are checked by the daemon, under
 * each thread's lock (the cutoff, the newer name); a pin is checked here,
 * against the thread's row as that computer lists it now.
 */
function replay(
  entry: Stored,
  threads: Record<string, ThreadSummary>,
): GroupRequest | "drop" | null {
  switch (entry.kind) {
    case "rename":
      return { type: "rename_thread_group", group: entry.group };
    case "ungroup":
      return {
        type: "ungroup_threads",
        group_id: entry.groupId,
        joined_before: entry.joinedBefore,
      };
    case "pin": {
      const row = threads[entry.threadId];
      if (!row) return null;
      if (row.group?.id !== entry.groupId || row.pinned === entry.pin) return "drop";
      return entry.pin
        ? { type: "pin_thread", thread_id: entry.threadId }
        : { type: "unpin_thread", thread_id: entry.threadId };
    }
  }
}

type GroupRequest =
  | { type: "rename_thread_group"; group: ThreadGroup }
  | { type: "ungroup_threads"; group_id: string; joined_before?: string }
  | { type: "pin_thread"; thread_id: ThreadId }
  | { type: "unpin_thread"; thread_id: ThreadId };

function send(
  key: string,
  machine: MachineKey,
  request: GroupRequest,
  answered?: () => void,
): void {
  if (inFlight.has(key) || (retryAt.get(key) ?? 0) > Date.now()) return;
  const client = clientFor(machine);
  if (!client) return;
  inFlight.add(key);
  void client
    .request(request)
    .then(() => {
      retryAt.delete(key);
      answered?.();
    })
    .catch(() => {
      // Still pending: a list or connection change after the pause tries again.
      retryAt.set(key, Date.now() + RETRY_MS);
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
