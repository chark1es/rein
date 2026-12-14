/**
 * Each connected computer's load warnings (ADR-140).
 *
 * Every computer's daemon says its own state in its `hello` and then as
 * `host_load_changed` frames; this keeps the newest by computer. It is in
 * the startup bundle because the sidebar asks it one cheap question (is any
 * computer short of anything?) before it loads the notice itself.
 */

import { useSyncExternalStore } from "react";
import type { HostLoad, LoadAgent } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { formatNumber } from "@/lib/i18n";
import { type MachineKey, splitThreadId } from "@/lib/store/machines";

type Loads = Readonly<Record<MachineKey, HostLoad>>;

/** What each computer last said, and the connection that said it. */
type Said = { readonly load: HostLoad; readonly from: ReinClient | null };

let said: Readonly<Record<MachineKey, Said>> = {};
/** What is shown: what reachable computers said. */
let loads: Loads = {};
/**
 * Connections that are down or retrying: what they said is kept but not
 * shown, so an unreachable computer offers no Stop. It shows again when
 * the connection is back.
 */
const unreachable = new WeakSet<ReinClient>();
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Recomputes what is shown; tells the listeners when it changed. */
function update(): void {
  const next: Record<MachineKey, HostLoad> = {};
  for (const [key, entry] of Object.entries(said)) {
    if (entry.from === null || !unreachable.has(entry.from)) next[key] = entry.load;
  }
  const keys = Object.keys(next);
  const same =
    keys.length === Object.keys(loads).length && keys.every((key) => loads[key] === next[key]);
  if (same) return;
  loads = next;
  emit();
}

/** Every reachable computer's load, by computer. */
export function getHostLoads(): Loads {
  return loads;
}

/**
 * Sets one computer's load as `from` said it; `null` forgets it (offline,
 * or an older daemon).
 */
export function setHostLoad(
  key: MachineKey,
  load: HostLoad | null,
  from: ReinClient | null = null,
): void {
  if (load === null) {
    if (!(key in said)) return;
    const { [key]: _gone, ...rest } = said;
    said = rest;
  } else {
    said = { ...said, [key]: { load, from } };
  }
  update();
}

/**
 * A connection's state changed: what its computer said shows only while it
 * is online (ADR-140).
 */
export function noteHostLoadConnection(app: ReinClient, online: boolean): void {
  if (online) unreachable.delete(app);
  else unreachable.add(app);
  update();
}

/** A size in gigabytes or megabytes, in the active language. */
export function formatSize(bytes: number): string {
  const gib = bytes / 1024 ** 3;
  return gib >= 1
    ? formatNumber(gib, {
        style: "unit",
        unit: "gigabyte",
        maximumFractionDigits: gib < 10 ? 1 : 0,
      })
    : formatNumber(bytes / 1024 ** 2, {
        style: "unit",
        unit: "megabyte",
        maximumFractionDigits: 0,
      });
}

/** Whether `load` warns about anything. */
export function loadWarns(load: HostLoad | undefined): boolean {
  return (
    load !== undefined && (load.memory !== "none" || load.disk !== "none" || load.cpu !== "none")
  );
}

export function useHostLoads(): Loads {
  return useSyncExternalStore(subscribe, getHostLoads, getHostLoads);
}

/** Whether any connected computer warns about anything. */
export function useAnyHostLoad(): boolean {
  const any = () => Object.values(loads).some(loadWarns);
  return useSyncExternalStore(subscribe, any, any);
}

/** The load of the computer a merged-list row is on, while memory or CPU is short. */
export function culpritLoad(all: Loads, rowId: string, front: MachineKey | null): HostLoad | null {
  const { machine } = splitThreadId(rowId);
  const key = machine ?? front;
  if (key === null) return null;
  const load = all[key];
  if (!load || (load.memory === "none" && load.cpu === "none")) return null;
  return load;
}

/**
 * The thread's agent, when its computer names it among the heaviest while
 * memory or CPU is short: its row is marked. `rowId` is the merged list's id
 * and `front` the computer in front.
 */
export function loadCulprit(all: Loads, rowId: string, front: MachineKey | null): LoadAgent | null {
  const load = culpritLoad(all, rowId, front);
  const { threadId } = splitThreadId(rowId);
  return load?.agents.find((agent) => agent.thread_id === threadId) ?? null;
}

/**
 * Whether an agent's figure is its CPU: the computer ranked its agents by
 * CPU and has a rate for it. List and row marks both follow the computer's
 * own ranking, so they never disagree with its order.
 */
export function showsCpu(load: HostLoad | null | undefined, agent: LoadAgent): boolean {
  return load?.agents_by === "cpu" && agent.cpu_cores !== undefined;
}

export function useLoadCulprit(rowId: string, front: MachineKey | null): LoadAgent | null {
  const read = () => loadCulprit(loads, rowId, front);
  return useSyncExternalStore(subscribe, read, read);
}

/** The computer each connection last spoke for. */
const spokeFor = new WeakMap<ReinClient, MachineKey>();

/**
 * What one connection says about its computer's load: its hello's (the
 * app's ready handler passes it) or a push. `key` is the connection's
 * computer now, or null when it is no longer one. The computer in front can
 * change while a connection lives: what it said goes with it.
 */
export function noteHostLoad(app: ReinClient, key: MachineKey | null, load: HostLoad | null): void {
  const last = spokeFor.get(app);
  if (last !== undefined && last !== key) setHostLoad(last, null);
  if (key === null) {
    spokeFor.delete(app);
    return;
  }
  spokeFor.set(app, key);
  setHostLoad(key, load, app);
}

/** A connection went offline: what it said is stale. */
export function forgetHostLoad(app: ReinClient): void {
  const last = spokeFor.get(app);
  if (last === undefined) return;
  spokeFor.delete(app);
  setHostLoad(last, null);
}

const wired = new WeakSet<ReinClient>();

/** Follows one connection's pushes; `keyOf` names its computer when asked. */
export function wireHostLoad(app: ReinClient, keyOf: () => MachineKey | null): void {
  if (wired.has(app)) return;
  wired.add(app);
  app.onHostLoad((load) => noteHostLoad(app, keyOf(), load));
}

/** Resets the store between tests. */
export function resetHostLoadsForTests(): void {
  said = {};
  update();
}
