/**
 * Every computer this device keeps connected (ADR-115).
 *
 * The app holds one live connection per computer: on the desktop its own
 * daemon and every enabled computer on the account, on the phone and the web
 * every enabled computer on the account. One of them is in front: its threads,
 * logs and hosts fill the app store's usual fields, so every screen that shows
 * one thread keeps reading them as it always did. The others keep their own
 * connection and their own copy of those fields (`MachineSlice`), which their
 * events keep current. Bringing one to the front swaps the copies; nothing is
 * dropped, no handshake is redone and nothing is read again.
 *
 * Thread ids are unique per daemon, not across them. The merged list names a
 * thread of a computer that is not in front by a scoped id (`thread@@machine`)
 * so two computers can never share a row, a selection or a pending action.
 *
 * This module is pure: types, keys and the merge. The store owns the clients.
 */

import type { HostSummary, MachineColor, ThreadSummary } from "@/gen";
import { type PatchedThreads, shownThreads } from "./pendingPatches";

/**
 * `local` for this device's own way in, `machine:<id>` for a computer on the
 * account, `ssh:<id>` for one the desktop added over SSH (ADR-142),
 * `wsl:<distro>` for a WSL distribution reached directly over loopback (ADR-179).
 */
export type MachineKey = string;

/** The desktop's own daemon, or the phone's direct pairing or daemon URL. */
export const LOCAL_MACHINE: MachineKey = "local";

export function machineKeyFor(machineId: string): MachineKey {
  return `machine:${machineId}`;
}

/** A computer the desktop added over SSH (ADR-142), by the shell's id for it. */
export function sshMachineKey(id: string): MachineKey {
  return `ssh:${id}`;
}

/** The shell's id of a computer added over SSH, or null for any other key. */
export function sshIdOf(key: MachineKey | null): string | null {
  return key?.startsWith("ssh:") ? key.slice("ssh:".length) : null;
}

/** A WSL distribution reached directly over loopback by the desktop (ADR-179). */
export function wslMachineKey(distro: string): MachineKey {
  return `wsl:${distro}`;
}

/** The distribution name of a direct WSL machine key, or null for any other key. */
export function wslDistroOf(key: MachineKey | null): string | null {
  return key?.startsWith("wsl:") ? key.slice("wsl:".length) : null;
}

/** The rein-connect machine id a key names, or null for this device's own way in. */
export function machineIdOf(key: MachineKey | null): string | null {
  return key?.startsWith("machine:") ? key.slice("machine:".length) : null;
}

/** What the app shows about one connected computer. */
export type MachineInfo = {
  key: MachineKey;
  /** Connect's name for it; for `local`, the daemon's own host name once known. */
  name: string;
  kind: "local" | "account" | "ssh" | "wsl";
  /** The rein-connect machine id, when it has one. */
  machineId: string | null;
  /**
   * Whether it is usually on (its daemon's `hello`, remembered on this
   * device): `false` for a computer that is often offline, `null` unknown.
   */
  alwaysOn: boolean | null;
  /**
   * The computer said its own name (ADR-141): its `hello` or a
   * `hosts_changed` named it. Connect's machine list, which can be older, no
   * longer replaces that name; a rename pushed by rein-connect still does.
   */
  named?: boolean;
  /** The daemon's own host name, which the computer goes by when nobody named it. */
  hostName?: string | null;
  /** Whether its daemon renames the computer itself (`set_computer_name`). */
  renameable?: boolean;
  /**
   * Its colour (ADR-150), from its daemon's `hello` and pushes, remembered
   * on this device for when it cannot be reached. `null`: none picked.
   */
  color?: MachineColor | null;
  /**
   * Whether its daemon can store a colour: `false` for an older one, which
   * must be updated first; absent until it answered once.
   */
  colorSupported?: boolean;
};

/**
 * The name the computer in front goes by once it said one (ADR-141), for
 * the places that show its own host: null for an older daemon, which keeps
 * its host's name.
 */
export function focusedComputerName(state: {
  focus: MachineKey | null;
  machines: Record<MachineKey, MachineInfo>;
}): string | null {
  const front = state.focus === null ? undefined : state.machines[state.focus];
  return front?.named && front.name ? front.name : null;
}

// ---------------------------------------------------------------------------
// Scoped thread ids
// ---------------------------------------------------------------------------

/** What joins a thread id to its computer in a scoped id. */
export const SCOPE_SEPARATOR = "@@";
const SCOPE = SCOPE_SEPARATOR;

/** A thread of a computer not in front, as the merged list names it. */
export function scopedThreadId(machine: MachineKey, threadId: string): string {
  return `${threadId}${SCOPE}${machine}`;
}

/**
 * Splits a merged-list id. A plain id names a thread of the computer in front
 * (`machine` null); a scoped one names its computer.
 */
export function splitThreadId(id: string): { machine: MachineKey | null; threadId: string } {
  const at = id.indexOf(SCOPE);
  if (at < 0) return { machine: null, threadId: id };
  return { machine: id.slice(at + SCOPE.length), threadId: id.slice(0, at) };
}

/**
 * A merged-list id as the computer in front's daemon names it, or null when
 * it is another computer's (`thread@@machine`) and names nothing there.
 * Whatever sends a selected thread to the front's daemon reads it this way.
 */
export function frontThreadId(id: string | null): string | null {
  return id !== null && splitThreadId(id).machine === null ? id : null;
}

/** A host of a computer not in front, as the merged list names it. */
export function scopedHostId(machine: MachineKey, hostId: string): string {
  return `${hostId}${SCOPE}${machine}`;
}

// ---------------------------------------------------------------------------
// The merged list
// ---------------------------------------------------------------------------

/** One computer's threads and hosts, as the merge reads them. */
export type MachineRows = {
  key: MachineKey;
  threads: Record<string, ThreadSummary>;
  hosts: Record<string, HostSummary>;
};

/**
 * Each summary's scoped copy, kept by identity: a summary that did not change
 * keeps its copy, so the merged list keeps its rows' identity too and a row
 * redraws only when its own thread changes (ADR-114).
 */
const scopedCopies = new Map<MachineKey, WeakMap<ThreadSummary, ThreadSummary>>();
const scopedHosts = new Map<MachineKey, WeakMap<HostSummary, HostSummary>>();

function scopedSummary(machine: MachineKey, summary: ThreadSummary): ThreadSummary {
  let copies = scopedCopies.get(machine);
  if (!copies) {
    copies = new WeakMap();
    scopedCopies.set(machine, copies);
  }
  const known = copies.get(summary);
  if (known) return known;
  const copy: ThreadSummary = {
    ...summary,
    thread_id: scopedThreadId(machine, summary.thread_id),
    host: scopedHostId(machine, summary.host),
    parent_thread_id:
      summary.parent_thread_id === null ? null : scopedThreadId(machine, summary.parent_thread_id),
  };
  // A side chat names its thread on the same computer (ADR-112): scoped too,
  // so the merged list files it under its own thread and no other.
  if (summary.side_chat_of != null)
    copy.side_chat_of = scopedThreadId(machine, summary.side_chat_of);
  copies.set(summary, copy);
  return copy;
}

function scopedHost(machine: MachineKey, host: HostSummary): HostSummary {
  let copies = scopedHosts.get(machine);
  if (!copies) {
    copies = new WeakMap();
    scopedHosts.set(machine, copies);
  }
  const known = copies.get(host);
  if (known) return known;
  const copy: HostSummary = { ...host, host_id: scopedHostId(machine, host.host_id) };
  copies.set(host, copy);
  return copy;
}

/**
 * The computer in front's threads under their own ids, and every other
 * computer's under scoped ids, in one map; their hosts likewise. With no
 * other computer the input comes back as it is.
 */
export function mergeMachineRows(
  front: { threads: Record<string, ThreadSummary>; hosts: Record<string, HostSummary> },
  others: readonly MachineRows[],
): { threads: Record<string, ThreadSummary>; hosts: Record<string, HostSummary> } {
  if (others.length === 0) return front;
  const threads: Record<string, ThreadSummary> = { ...front.threads };
  const hosts: Record<string, HostSummary> = { ...front.hosts };
  for (const other of others) {
    for (const summary of Object.values(other.threads)) {
      const copy = scopedSummary(other.key, summary);
      threads[copy.thread_id] = copy;
    }
    for (const host of Object.values(other.hosts)) {
      const copy = scopedHost(other.key, host);
      hosts[copy.host_id] = copy;
    }
  }
  return { threads, hosts };
}

/** What `everyThreadScoped` read last, by identity. */
let lastEvery: {
  focus: MachineKey | null;
  threads: Record<string, ThreadSummary>;
  others: Record<MachineKey, { threads: Record<string, ThreadSummary> }>;
  result: Record<string, ThreadSummary>;
} | null = null;

/**
 * Every connected computer's threads under scoped ids, the computer in front
 * included (ADR-115). The ids stay the same whichever computer is in front,
 * so a watcher that remembers threads (the notifier) never sees one thread
 * under two ids, or two threads under one.
 */
export function everyThreadScoped(input: {
  focus?: MachineKey | null;
  threads: Record<string, ThreadSummary>;
  elsewhere?: Record<MachineKey, { threads: Record<string, ThreadSummary> }>;
}): Record<string, ThreadSummary> {
  const state = {
    focus: input.focus ?? null,
    threads: input.threads,
    elsewhere: input.elsewhere ?? {},
  };
  if (
    lastEvery !== null &&
    lastEvery.focus === state.focus &&
    lastEvery.threads === state.threads &&
    Object.keys(lastEvery.others).length === Object.keys(state.elsewhere).length &&
    Object.entries(state.elsewhere).every(
      ([key, slice]) => lastEvery?.others[key]?.threads === slice.threads,
    )
  ) {
    return lastEvery.result;
  }
  const result: Record<string, ThreadSummary> = {};
  const add = (key: MachineKey, threads: Record<string, ThreadSummary>) => {
    for (const summary of Object.values(threads)) {
      const copy = scopedSummary(key, summary);
      result[copy.thread_id] = copy;
    }
  };
  // Before a computer is in front (boot), its threads keep their own ids.
  if (state.focus !== null) add(state.focus, state.threads);
  else Object.assign(result, state.threads);
  for (const [key, slice] of Object.entries(state.elsewhere)) add(key, slice.threads);
  lastEvery = { focus: state.focus, threads: state.threads, others: state.elsewhere, result };
  return result;
}

/**
 * A merged-list id made stable: a plain id names the computer in front's
 * thread, so it is scoped with that computer.
 */
export function stableThreadId(id: string, front: MachineKey | null): string {
  const { machine, threadId } = splitThreadId(id);
  const key = machine ?? front;
  return key === null ? id : scopedThreadId(key, threadId);
}

/** What `mergedRows` read last, by identity. */
let lastMerge: {
  threads: Record<string, ThreadSummary>;
  hosts: Record<string, HostSummary>;
  others: readonly MachineRows[];
  result: { threads: Record<string, ThreadSummary>; hosts: Record<string, HostSummary> };
} | null = null;

/**
 * Every connected computer's threads in one list (ADR-115), from the store's
 * own fields: the computer in front under its own ids, the others scoped,
 * each as its pending actions leave it (ADR-296).
 * The answer is kept while none of the lists or host maps it read changed,
 * so a background computer's connection state moving does not rebuild it.
 */
export function mergedRows(
  state: PatchedThreads & {
    hosts: Record<string, HostSummary>;
    elsewhere?: Record<MachineKey, PatchedThreads & { hosts: Record<string, HostSummary> }>;
  },
): { threads: Record<string, ThreadSummary>; hosts: Record<string, HostSummary> } {
  const others: MachineRows[] = Object.entries(state.elsewhere ?? {}).map(([key, slice]) => ({
    key,
    threads: shownThreads(slice),
    hosts: slice.hosts,
  }));
  const threads = shownThreads(state);
  if (
    lastMerge !== null &&
    lastMerge.threads === threads &&
    lastMerge.hosts === state.hosts &&
    lastMerge.others.length === others.length &&
    lastMerge.others.every(
      (other, index) =>
        other.key === others[index]?.key &&
        other.threads === others[index]?.threads &&
        other.hosts === others[index]?.hosts,
    )
  ) {
    return lastMerge.result;
  }
  const result = mergeMachineRows({ threads, hosts: state.hosts }, others);
  lastMerge = { threads, hosts: state.hosts, others, result };
  return result;
}

/**
 * The computer a merged-list row belongs to: its scope, or the one in front
 * for a plain id.
 */
export function machineOfRow(id: string, front: MachineKey | null): MachineKey | null {
  return splitThreadId(id).machine ?? front;
}

// ---------------------------------------------------------------------------
// Often offline (T3's rule)
// ---------------------------------------------------------------------------

/** How a computer's state is shown. */
export type MachinePresence = "online" | "connecting" | "asleep" | "offline";

/**
 * How to show one computer. One that is often offline (`alwaysOn: false`)
 * and not answering while another computer is up is `asleep`: its normal
 * state, shown quietly, never as a problem (T3's `isExpectedOffline`).
 */
export function machinePresence(
  status: "connecting" | "online" | "degraded" | "offline",
  alwaysOn: boolean | null,
  anotherOnline: boolean,
): MachinePresence {
  if (status === "online") return "online";
  if (alwaysOn === false && anotherOnline) return "asleep";
  // A degraded link is re-dialing (ADR-091): not up, but not given up on.
  return status === "offline" ? "offline" : "connecting";
}

// ---------------------------------------------------------------------------
// Remembered on this device
// ---------------------------------------------------------------------------

const ALWAYS_ON_KEY = "rein.machines.always-on";
const LAST_NEW_THREAD_KEY = "rein.machines.new-thread";

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function readRecord(key: string): Record<string, unknown> {
  try {
    const raw = storage()?.getItem(key);
    const parsed: unknown = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

/** The last answer each computer gave about being usually on. */
export function readAlwaysOn(): Record<MachineKey, boolean> {
  const out: Record<MachineKey, boolean> = {};
  for (const [key, value] of Object.entries(readRecord(ALWAYS_ON_KEY))) {
    if (typeof value === "boolean") out[key] = value;
  }
  return out;
}

/** Remembers a computer's answer; `null` forgets it. */
export function writeAlwaysOn(key: MachineKey, alwaysOn: boolean | null): void {
  const record = readAlwaysOn();
  if (alwaysOn === null) delete record[key];
  else record[key] = alwaysOn;
  try {
    storage()?.setItem(ALWAYS_ON_KEY, JSON.stringify(record));
  } catch {
    // The answer is asked again at the next hello.
  }
}

const MACHINE_COLORS_KEY = "rein.machines.colors";
const COLOR_NAMES: ReadonlySet<string> = new Set<MachineColor>([
  "graphite",
  "teal",
  "moss",
  "violet",
  "rose",
  "copper",
]);

/** The colour each computer last said it wears (ADR-150). */
export function readMachineColors(): Record<MachineKey, MachineColor> {
  const out: Record<MachineKey, MachineColor> = {};
  for (const [key, value] of Object.entries(readRecord(MACHINE_COLORS_KEY))) {
    if (typeof value === "string" && COLOR_NAMES.has(value)) out[key] = value as MachineColor;
  }
  return out;
}

/** Remembers a computer's colour; `null` forgets it. */
export function writeMachineColor(key: MachineKey, color: MachineColor | null): void {
  const record = readMachineColors();
  if (color === null) delete record[key];
  else record[key] = color;
  try {
    storage()?.setItem(MACHINE_COLORS_KEY, JSON.stringify(record));
  } catch {
    // The colour is said again at the next hello.
  }
}

/** The computer the last new thread was started on, on this device. */
export function readLastNewThreadMachine(): MachineKey | null {
  try {
    return storage()?.getItem(LAST_NEW_THREAD_KEY) ?? null;
  } catch {
    return null;
  }
}

export function writeLastNewThreadMachine(key: MachineKey): void {
  try {
    storage()?.setItem(LAST_NEW_THREAD_KEY, key);
  } catch {
    // The picker falls back on this computer.
  }
}

/**
 * The computer a new thread starts on: the one the last thread was started
 * on while it is online, else this device's own daemon, else one that is
 * online (the one in front first), else the one in front.
 */
export function defaultNewThreadMachine(
  connected: readonly MachineKey[],
  front: MachineKey | null,
  online: (key: MachineKey) => boolean,
  last: MachineKey | null = readLastNewThreadMachine(),
): MachineKey | null {
  if (last !== null && connected.includes(last) && online(last)) return last;
  if (connected.includes(LOCAL_MACHINE)) return LOCAL_MACHINE;
  if (front !== null && online(front)) return front;
  return connected.find(online) ?? front ?? connected[0] ?? null;
}
