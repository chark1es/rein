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

let loads: Loads = {};
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Every connected computer's load, by computer. */
export function getHostLoads(): Loads {
  return loads;
}

/** Sets one computer's load; `null` forgets it (offline, or an older daemon). */
export function setHostLoad(key: MachineKey, load: HostLoad | null): void {
  if (load === null) {
    if (!(key in loads)) return;
    const { [key]: _gone, ...rest } = loads;
    loads = rest;
  } else {
    if (loads[key] === load) return;
    loads = { ...loads, [key]: load };
  }
  emit();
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

/**
 * The thread's agent, when its computer names it among the heaviest while
 * memory or CPU is short: its row is marked. `rowId` is the merged list's id
 * and `front` the computer in front.
 */
export function loadCulprit(all: Loads, rowId: string, front: MachineKey | null): LoadAgent | null {
  const { machine, threadId } = splitThreadId(rowId);
  const key = machine ?? front;
  if (key === null) return null;
  const load = all[key];
  if (!load || (load.memory === "none" && load.cpu === "none")) return null;
  return load.agents.find((agent) => agent.thread_id === threadId) ?? null;
}

export function useLoadCulprit(rowId: string, front: MachineKey | null): LoadAgent | null {
  const read = () => loadCulprit(loads, rowId, front);
  return useSyncExternalStore(subscribe, read, read);
}

const wired = new WeakSet<ReinClient>();

/**
 * Follows one computer's connection: its hello's state, each change after
 * it, and nothing once it is offline (what it said is stale by then).
 * `keyOf` names the connection's computer at the moment it is asked, or
 * null when it is no longer one.
 */
export function wireHostLoad(app: ReinClient, keyOf: () => MachineKey | null): void {
  if (wired.has(app)) return;
  wired.add(app);
  // The computer in front can change while this connection lives: what it
  // said goes with it.
  let last: MachineKey | null = null;
  const put = (load: HostLoad | null) => {
    const key = keyOf();
    if (last !== null && last !== key) setHostLoad(last, null);
    last = key;
    if (key !== null) setHostLoad(key, load);
  };
  app.onReady((info) => put(info.hostLoad ?? null));
  app.onHostLoad((load) => put(load));
  app.onStatus((connection) => {
    if (connection.status === "offline" && last !== null) {
      setHostLoad(last, null);
      last = null;
    }
  });
}

/** Resets the store between tests. */
export function resetHostLoadsForTests(): void {
  loads = {};
  emit();
}
