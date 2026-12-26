/**
 * How much room each connected computer last said it has.
 *
 * Asked only while the automatic choice is on, more than one computer is
 * connected and the app is on screen. A computer answers from its own last
 * sample, so asking costs it nothing. An answer is used until it is
 * `STALE_MS` old; after that the computer's room is not known.
 */

import { useSyncExternalStore } from "react";
import type { MachineCapacity } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientFor, connectedMachines, onMachineReady, sliceFor } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { getHostLoads, useHostLoads } from "../hostLoad/hostLoadStore";
import { autoMachineSettings, subscribeAutoMachine } from "./settings";

/** How often each computer is asked. */
export const REFRESH_MS = 20_000;
/** The daemon's `CAPACITY_STALE_MS`, counted from its own sample. */
export const STALE_MS = 60_000;

type Said = { capacity: MachineCapacity; at: number; from: ReinClient };

let said: Readonly<Record<MachineKey, Said>> = {};
/** Changes when what is shown may have: an answer, or one that got old. */
let version = 0;
const asking = new Set<ReinClient>();
const listeners = new Set<() => void>();

function emit(): void {
  version += 1;
  for (const listener of [...listeners]) listener();
}

/**
 * What `machine` said, while it is recent and still from the connection it
 * has now; null otherwise.
 */
export function capacityOf(machine: MachineKey, now = Date.now()): MachineCapacity | null {
  const entry = said[machine];
  if (!entry || entry.from !== clientFor(machine)) return null;
  // A clock set back would make an old answer look new: not known then.
  const waited = now - entry.at;
  if (waited < 0 || entry.capacity.age_ms + waited > STALE_MS) return null;
  return entry.capacity;
}

async function ask(machine: MachineKey): Promise<void> {
  const app = clientFor(machine);
  // An older daemon cannot parse the request, so it is not sent there.
  if (!app || asking.has(app) || getHostLoads()[machine]?.answers_capacity !== true) return;
  asking.add(app);
  try {
    const response = await app.request({ type: "get_machine_capacity" });
    if (response.type !== "machine_capacity" || !response.capacity) return;
    said = { ...said, [machine]: { capacity: response.capacity, at: Date.now(), from: app } };
    emit();
  } catch {
    // The last answer stands until it is stale; the next round asks again.
  } finally {
    asking.delete(app);
  }
}

function hidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/** Asks every online computer now, when the choice is on and there is one. */
export function refreshCapacities(): void {
  if (!autoMachineSettings().automatic || hidden()) return;
  const machines = connectedMachines().filter(
    (machine) => sliceFor(machine)?.connection.status === "online",
  );
  if (machines.length < 2) return;
  for (const machine of machines) void ask(machine);
}

let stop: (() => void) | null = null;

/** Keeps the answers fresh until the returned function is called. */
export function startCapacitySync(): () => void {
  if (stop) return stop;
  let timer: ReturnType<typeof setInterval> | null = null;
  const arm = () => {
    const { automatic } = autoMachineSettings();
    if (automatic && timer === null) {
      refreshCapacities();
      timer = setInterval(() => {
        refreshCapacities();
        // An answer may have become stale since: what is shown follows.
        emit();
      }, REFRESH_MS);
    } else if (!automatic && timer !== null) {
      clearInterval(timer);
      timer = null;
      said = {};
      emit();
    }
  };
  const settings = subscribeAutoMachine(arm);
  // Asked after the handshake is handled: the hello says whether it answers.
  const ready = onMachineReady(() => queueMicrotask(refreshCapacities));
  const page = typeof document === "undefined" ? null : document;
  page?.addEventListener("visibilitychange", refreshCapacities);
  arm();
  stop = () => {
    settings();
    ready();
    page?.removeEventListener("visibilitychange", refreshCapacities);
    if (timer !== null) clearInterval(timer);
    stop = null;
  };
  return stop;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

const readVersion = () => version;

/** Renders again when an answer comes or gets old, or a warning changes. */
export function useCapacities(): void {
  useHostLoads();
  useSyncExternalStore(subscribe, readVersion, readVersion);
}

/** Test hook: forgets every answer. */
export function resetCapacitiesForTests(): void {
  stop?.();
  said = {};
  asking.clear();
  emit();
}
