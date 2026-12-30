/**
 * This device's one saved-threads store (ADR-094), and the ways to forget it.
 *
 * Kept apart from the app store so account code can forget saved threads
 * without loading the whole store, and so a forget can be ordered against the
 * saves the app store makes: every forget starts a new epoch, and a save that
 * began in an older epoch is dropped.
 */

import { forgetDraftEdits } from "@/features/composer/draftUndo";

import { indexedDbBackend } from "./backend";
import { ThreadCache } from "./threadCache";

/** The store; `undefined` until first asked for, `null` where there is none. */
let threadCache: ThreadCache | null | undefined;
let epoch = 0;
/** The daemon the live connection reached, and the target it was reached through. */
let live: { target: string | null; hostKey: string } | null = null;

/**
 * Records the identity the live connection reached (the app store does, at
 * each hello). Forgetting its target also forgets this host, even before
 * the first save wrote the target's pointer.
 */
export function noteLiveIdentity(
  identity: { target: string | null; hostKey: string } | null,
): void {
  live = identity;
}

/** The saved-threads store, or null when this browser keeps no IndexedDB. */
export function savedThreads(): ThreadCache | null {
  if (threadCache === undefined) {
    const backend = indexedDbBackend();
    threadCache = backend ? new ThreadCache(backend) : null;
  }
  return threadCache;
}

/** Replaces the store (tests); `null` turns saving off. */
export function replaceSavedThreads(cache: ThreadCache | null): void {
  threadCache = cache;
  epoch += 1;
  live = null;
}

/** Changes whenever saved threads are forgotten. */
export function savedThreadsEpoch(): number {
  return epoch;
}

/**
 * Forgets every saved thread on this device. Signing out calls it: nothing
 * from an account stays readable after leaving it.
 */
export async function forgetSavedThreads(): Promise<void> {
  epoch += 1;
  forgetDraftEdits();
  const cache = savedThreads();
  if (!cache) return;
  try {
    await cache.clearAll();
  } catch {
    // Storage that refuses the delete refused the writes too.
  }
}

/**
 * Forgets what one target (`machine:<id>`, `paired:<daemon key>`) last
 * reached, and that daemon's saved threads, when the person removes or
 * replaces it.
 */
export async function forgetSavedTarget(target: string): Promise<void> {
  epoch += 1;
  forgetDraftEdits();
  const cache = savedThreads();
  if (!cache) return;
  const connected = live !== null && live.target === target ? live.hostKey : null;
  try {
    await cache.clearTarget(target);
    if (connected !== null) await cache.clearHost(connected);
  } catch {
    // Storage that refuses the delete refused the writes too.
  }
}

/** The account's computers when its list was last read. */
let listedMachines: ReadonlySet<string> = new Set();

/**
 * Forgets saved threads of rein-connect machines no longer in the account,
 * after a complete machine list: a removed computer takes its threads with it.
 */
export function forgetRemovedMachines(machineIds: Iterable<string>): void {
  const keep = new Set(machineIds);
  // Every refresh of the list comes here: only a computer that went counts.
  if ([...listedMachines].some((id) => !keep.has(id))) forgetDraftEdits();
  listedMachines = keep;
  const cache = savedThreads();
  if (!cache) return;
  // The live connection's computer left the account: nothing it shows may be
  // written back, now or by a save already queued (rule A).
  const retire = () => {
    epoch += 1;
    live = null;
  };
  if (live?.target?.startsWith("machine:") && !keep.has(live.target.slice("machine:".length))) {
    retire();
  }
  void cache
    .keepMachines(keep, (gone) => {
      if (live !== null && gone.has(live.hostKey)) retire();
    })
    .catch(() => undefined);
}
