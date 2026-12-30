/**
 * One kind of computer setting (a `get_…` / `set_…` pair), read and written
 * on the computers the Settings scope names (ADR-159), as T3 Code's scoped
 * settings are.
 *
 * - Values are kept per computer, so switching the scope never shows one
 *   computer's values under another's name, not even for a frame.
 * - Each page mount and each reconnect reads every target again; what was
 *   read before stays on screen until the answer arrives, and an answer
 *   through a client that has since been replaced is dropped.
 * - A write goes to every target at once, each through its own client. It
 *   is built on a fresh read of that computer's value (unless the resource
 *   only ever sends the changed fields), so a change made elsewhere since the
 *   page opened is never written back over. A computer that cannot be read
 *   or reached at that moment is counted as not saved and named.
 * - A write shows at once and stays shown until its computer answers; the
 *   answer replaces it, and a refusal drops it on that computer alone.
 * - An answer always lands on the computer the write was sent to, whatever
 *   the scope or the computer in front is by then.
 * - One target set per field: a field's value, Mixed, loading, read errors,
 *   the computers too old for it and its writes all come from the same
 *   computers (`FieldSpec`), so a control never shows one set and writes
 *   another.
 */

import { useEffect, useMemo, useSyncExternalStore } from "react";

import type { ProtoError } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatList, i18n } from "@/lib/i18n";
import { clientFor, type MachineSlice, pushToast, sliceFor, useApp } from "@/lib/store/appStore";
import { type MachineKey, readAlwaysOn } from "@/lib/store/machines";
import { isRetired, onOwnerRetired, pageOwner } from "@/lib/store/pageOwner";

import { type ResolvedSettingsScope, type ScopeComputer, useResolvedSettingsScope } from "./scope";

export type ScopedResource<T extends object> = {
  id: string;
  /** Whether this computer's daemon has the requests at all (an older one does not). */
  supported: (slice: MachineSlice, client: ReinClient | null) => boolean;
  /** Reads the computer's value. */
  read: (client: ReinClient, key: MachineKey) => Promise<T>;
  /** Saves `next` (the computer's own value with the change); answers with what it stored. */
  write: (client: ReinClient, next: T, patch: Partial<T>, key: MachineKey) => Promise<T>;
  /** After a computer stored a change, e.g. to keep the app's own copy for the computer in front. */
  saved?: (key: MachineKey, value: T) => void;
  /**
   * The write sends only the fields in `patch`, never the rest of `next`, so
   * it needs no fresh read first.
   */
  partial?: true;
};

type Pending<T> = { id: number; patch: Partial<T> };

export type ResourceEntry<T> = {
  /** What the computer last said it stores; `null` until it has answered. */
  base: T | null;
  pending: Pending<T>[];
  loading: boolean;
  error: ProtoError | null;
  /** The client the value was read through: a new connection reads again. */
  source: ReinClient | null;
  /** The latest read asked; an older one's answer is dropped. */
  read: number;
  /** The client a read is on its way through, or `null` when none is. */
  reading: ReinClient | null;
};

type Store<T> = {
  entries: Record<MachineKey, ResourceEntry<T>>;
  /** Whose each entry is (`pageOwner.ts`): another computer can come to have the key. */
  owners: Map<MachineKey, string>;
  listeners: Set<() => void>;
};

const stores = new Map<string, Store<object>>();
let nextWrite = 1;
let nextRead = 1;

function storeOf<T extends object>(resource: ScopedResource<T>): Store<T> {
  let store = stores.get(resource.id);
  if (!store) {
    store = { entries: {}, owners: new Map(), listeners: new Set() };
    stores.set(resource.id, store);
  }
  return store as unknown as Store<T>;
}

// What a computer said goes with it. A read still on its way then finds no entry
// that waits for it.
onOwnerRetired(() => {
  for (const store of stores.values()) {
    const gone = [...store.owners].flatMap(([key, owner]) => (isRetired(owner) ? [key] : []));
    if (gone.length === 0) continue;
    for (const key of gone) store.owners.delete(key);
    store.entries = Object.fromEntries(
      Object.entries(store.entries).filter(([key]) => !gone.includes(key)),
    );
    for (const listener of store.listeners) listener();
  }
});

const EMPTY: ResourceEntry<never> = {
  base: null,
  pending: [],
  loading: false,
  error: null,
  source: null,
  read: 0,
  reading: null,
};

function entryOf<T extends object>(store: Store<T>, key: MachineKey): ResourceEntry<T> {
  return store.entries[key] ?? (EMPTY as ResourceEntry<T>);
}

function patchEntry<T extends object>(
  store: Store<T>,
  key: MachineKey,
  change: (entry: ResourceEntry<T>) => Partial<ResourceEntry<T>>,
): void {
  const entry = entryOf(store, key);
  store.entries = { ...store.entries, [key]: { ...entry, ...change(entry) } };
  for (const listener of store.listeners) listener();
}

/** The value a computer shows: what it stores with the writes still on their way. */
export function shownValue<T extends object>(entry: ResourceEntry<T>): T | null {
  if (!entry.base) return null;
  if (entry.pending.length === 0) return entry.base;
  const value: T = { ...entry.base };
  for (const write of entry.pending) Object.assign(value, write.patch);
  return value;
}

/** One computer's value as shown now: what it stores, with its writes on their way. */
export function scopedValue<T extends object>(
  resource: ScopedResource<T>,
  key: MachineKey,
): T | null {
  return shownValue(entryOf(storeOf(resource), key));
}

/**
 * Reads one computer's value through its own client. What was read before
 * stays shown meanwhile; an answer that a newer read or a new connection has
 * overtaken is dropped.
 */
export async function loadScoped<T extends object>(
  resource: ScopedResource<T>,
  key: MachineKey,
): Promise<void> {
  const store = storeOf(resource);
  const client = clientFor(key);
  if (!client) return;
  const read = nextRead++;
  store.owners.set(key, pageOwner(key));
  patchEntry(store, key, () => ({ loading: true, read, reading: client }));
  const current = () => entryOf(store, key).read === read && clientFor(key) === client;
  try {
    const value = await resource.read(client, key);
    if (!current()) return;
    patchEntry(store, key, () => ({
      base: value,
      loading: false,
      error: null,
      source: client,
      reading: null,
    }));
  } catch (error) {
    if (!current()) return;
    patchEntry(store, key, () => ({
      loading: false,
      error: toProtoError(error),
      source: client,
      reading: null,
    }));
  }
}

/**
 * Reads every target again, as a page does when it opens and on reconnect. A
 * computer whose read is already on its way through its current client is
 * not asked twice (several groups on one page share a resource).
 */
function refresh<T extends object>(
  resource: ScopedResource<T>,
  targets: readonly ScopeComputer[],
): void {
  const store = storeOf(resource);
  for (const computer of targets) {
    const reading = entryOf(store, computer.key).reading;
    if (reading !== null && reading === clientFor(computer.key)) continue;
    void loadScoped(resource, computer.key);
  }
}

/**
 * What a write changes on one computer: the same fields everywhere, or
 * worked out from that computer's own value (and which computer it is). A
 * function that answers `null` leaves that computer out: nothing is sent and
 * it does not count as refused (the page names it beside the field).
 */
export type ScopedChange<T> =
  | Partial<T>
  | ((current: T, computer: ScopeComputer) => Partial<T> | null);

/**
 * How long a save waits on one computer: for a reconnect to finish, then
 * again for its fresh read to answer. A request alone waits out its whole
 * timeout (10 s, then as long again for the write); the save's answer, and the
 * notice that names the computers it missed, would wait with it.
 */
export const SAVE_REACH_MS = 3_000;

/**
 * Whether a save can reach this computer now. One that is often offline
 * (ADR-115) and not connected is asleep, its normal state: it is named at
 * once rather than waited for. Any other gets `SAVE_REACH_MS` to finish a
 * reconnect.
 */
async function reachable(key: MachineKey, client: ReinClient): Promise<boolean> {
  // Called as optional: a page's tests stand in a client with only `request`.
  const status = client.getSnapshot?.().status ?? "online";
  if (readAlwaysOn()[key] === false && status !== "online") return false;
  return (await client.reachableWithin?.(SAVE_REACH_MS)) ?? true;
}

/** Whether the connection shows up right now. */
function online(client: ReinClient): boolean {
  return (client.getSnapshot?.().status ?? "online") === "online";
}

/** A computer that did not answer a save in time. */
const NOT_REACHED = Symbol("not reached");

/**
 * A fresh read on one computer, given up with `NOT_REACHED` once it has gone
 * unanswered for `SAVE_REACH_MS`, whatever the connection shows. Neither the
 * status nor the handshake says a read will be answered: a relay transport
 * keeps its session (handshaken, socket open) while every path is down and
 * only shows "degraded" (ADR-091), and a computer that just slept still shows
 * "online" until liveness or the relay notices. Without the deadline the save
 * would wait out the request's 10 s timeout and its resends.
 *
 * Only ever the read: one given up never leads to a write. A write is not
 * timed, because one given up could still land on a computer the notice has
 * already named not reached.
 */
function readInTime<T>(work: Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(NOT_REACHED), SAVE_REACH_MS);
    work.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

/** The save under way to each computer, by resource. */
const underWay = new WeakMap<object, Map<MachineKey, Promise<unknown>>>();

/**
 * Runs `save` after the ones before it for the same resource and computer. A
 * save writes the whole object back with its own field changed: two at once
 * would both start from the same copy, and the later write would undo the
 * earlier one.
 */
function inTurn<T>(store: object, key: MachineKey, save: () => Promise<T>): Promise<T> {
  let saves = underWay.get(store);
  if (!saves) {
    saves = new Map();
    underWay.set(store, saves);
  }
  const mine = (saves.get(key) ?? Promise.resolve()).then(save, save);
  saves.set(key, mine);
  return mine;
}

/**
 * Writes the change to each target, side by side, on top of each one's own
 * value. Answers whether every target that was written stored it; a computer
 * that refused, or that cannot be reached right now, is named in one notice
 * while the others keep the change.
 */
export async function saveScoped<T extends object>(
  resource: ScopedResource<T>,
  targets: readonly ScopeComputer[],
  change: ScopedChange<T>,
  /** The field's rules: a computer whose fresh answer fails one is skipped, not written. */
  field: FieldSpec<T> = {},
): Promise<boolean> {
  // A change worked out from each computer's own value (a field nested in an
  // object, say): applied to what is shown now, then to the fresh read.
  const patchFor = (value: T | null, computer: ScopeComputer): Partial<T> | null =>
    typeof change === "function" ? (value ? change(value, computer) : {}) : change;
  const store = storeOf(resource);
  const failed: { computer: ScopeComputer; error: ProtoError }[] = [];
  await Promise.all(
    targets.map(async (computer) => {
      const client = clientFor(computer.key);
      if (!client) {
        failed.push({ computer, error: notReached() });
        return;
      }
      const id = nextWrite++;
      const owner = pageOwner(computer.key);
      store.owners.set(computer.key, owner);
      // What it answers once it has gone says nothing of the one that has its key.
      const patchOwn = (change: (latest: ResourceEntry<T>) => Partial<ResourceEntry<T>>) => {
        if (!isRetired(owner)) patchEntry(store, computer.key, change);
      };
      patchOwn((latest) => ({
        pending: [...latest.pending, { id, patch: patchFor(shownValue(latest), computer) ?? {} }],
      }));
      if (!(await reachable(computer.key, client))) {
        patchOwn((latest) => ({
          pending: latest.pending.filter((write) => write.id !== id),
        }));
        failed.push({ computer, error: notReached() });
        return;
      }
      const pressedFor = client.computer;
      const save = async (): Promise<void> => {
        try {
          // Built on what the computer stores now, never on a copy read before
          // another device changed it.
          const base = resource.partial
            ? (entryOf(store, computer.key).base ??
              (await readInTime(resource.read(client, computer.key))))
            : await readInTime(resource.read(client, computer.key));
          if (
            (field.policyKey &&
              sliceFor(computer.key)?.managedPolicy?.locked_settings.includes(field.policyKey)) ||
            (field.present && !field.present(base)) ||
            (field.editable && !field.editable(base)) ||
            (field.uses && !field.uses(base))
          ) {
            // Its daemon turns out not to have the field, or not to let this
            // device change it: nothing is sent, and the page names it beside
            // the field from this answer.
            patchOwn((latest) => ({
              base,
              error: null,
              source: client,
              pending: latest.pending.filter((write) => write.id !== id),
            }));
            return;
          }
          const patch = patchFor(base, computer);
          if (patch === null) {
            // Not for this computer after all (it lacks what the change names).
            patchOwn((latest) => ({
              base,
              source: client,
              pending: latest.pending.filter((write) => write.id !== id),
            }));
            return;
          }
          // A link that dropped since the read would hold the write in the
          // client's handshake wait (10 s) and send it after a reconnect; the
          // computer is named not reached instead, with nothing sent.
          // The same when another computer answers at its address by now.
          if (!online(client) || client.computer !== pressedFor) throw NOT_REACHED;
          const stored = await resource.write(client, { ...base, ...patch }, patch, computer.key);
          patchOwn((latest) => ({
            base: stored,
            error: null,
            source: client,
            pending: latest.pending.filter((write) => write.id !== id),
          }));
          resource.saved?.(computer.key, stored);
        } catch (error) {
          patchOwn((latest) => ({
            pending: latest.pending.filter((write) => write.id !== id),
          }));
          failed.push({
            computer,
            error: error === NOT_REACHED ? notReached() : toProtoError(error),
          });
        }
      };
      // A resource that sends only the changed field cannot undo another.
      await (resource.partial ? save() : inTurn(store, computer.key, save));
    }),
  );
  if (failed.length > 0) {
    const first = failed[0];
    pushToast({
      variant: "error",
      title: i18n.t("settings:scope.notSaved", {
        computers: formatList(failed.map((entry) => entry.computer.name)),
        count: failed.length,
      }),
      ...(first ? { description: errorWords(first.error).message } : {}),
    });
  }
  return failed.length === 0;
}

/** A computer that has no connection to send through. */
function notReached(): ProtoError {
  return { code: "internal", message: i18n.t("settings:scope.notReached"), hint: null };
}

/** Forgets every computer's values, between tests. */
export function resetScopedResourcesForTests(): void {
  stores.clear();
  nextWrite = 1;
  nextRead = 1;
}

/**
 * Which computers one field is for, among those that have the resource: a
 * daemon too old for the field (its hello says so), or one whose answer
 * leaves it out, is named beside the field and never written.
 */
export type FieldSpec<T> = {
  /** A managed setting may be read everywhere, but only written where unlocked. */
  policyKey?: string;
  supports?: (slice: MachineSlice) => boolean;
  present?: (value: T) => boolean;
  /**
   * Whether this device may change it there (the computer's answer says,
   * e.g. admin scope). One that may not is shown only while no target can
   * be changed, never written, and named.
   */
  editable?: (value: T) => boolean;
  /**
   * Whether the computer uses the field at all (memory on, say, for a memory
   * budget). One that does not is named, never written, and decides nothing
   * about what the field shows.
   */
  uses?: (value: T) => boolean;
};

export type ScopedSettings<T extends object> = {
  scope: ResolvedSettingsScope;
  /**
   * The values the field shows: the representative's (the computer in front
   * when it answered for the field, else the first that did). `null` while
   * none has.
   */
  value: T | null;
  /** Nothing has answered for the field yet, and a read is still on its way. */
  loading: boolean;
  /** Every read for the field failed and none is left on its way: the first error. */
  error: ProtoError | null;
  /** Targets too old for these settings; they are left out of reads and writes. */
  outdated: ScopeComputer[];
  /** Targets that read and write these settings. */
  writable: ScopeComputer[];
  /** The computers the field is written to: writable, with the field, not known to lack it. */
  targets: ScopeComputer[];
  /** Writable computers too old for the field, or whose answer lacks it: named beside it. */
  skipped: ScopeComputer[];
  /** Field targets whose latest read failed, cached value or not: named in the page's note. */
  unreadable: ScopeComputer[];
  /** Computers that answered but do not let this device change the field: named, never written. */
  readOnly: ScopeComputer[];
  /** Computers that answered but do not use the field: named, never written. */
  unused: ScopeComputer[];
  /** Whether any target can be changed from here. */
  canEdit: boolean;
  /** A write is on its way to at least one of the field's targets. */
  saving: boolean;
  /** Whether the field's answered targets disagree on what `pick` reads. */
  mixed: (pick: (value: T) => unknown) => boolean;
  save: (change: ScopedChange<T>) => Promise<boolean>;
  reload: () => void;
  /** The representative's value as the store holds it this moment, newer than this render. */
  current: () => T | null;
};

/** How one computer's read stands: answered, still on its way, or failed. */
type ReadState = "answered" | "pending" | "failed";

/**
 * A computer can be answered (a value to show) and failed (its latest read
 * failed) at once; one being read again after a failure is pending, not
 * failed, until that read ends.
 */
function readState<T>(entry: ResourceEntry<T> | undefined): ReadState[] {
  if (!entry) return ["pending"];
  const states: ReadState[] = [];
  if (entry.base !== null) states.push("answered");
  if (entry.error !== null && !entry.loading) states.push("failed");
  else if (entry.base === null) states.push("pending");
  return states;
}

/**
 * One field's view of the entries, from one target set: every part of what
 * the field shows and writes is worked out here, so none can use another set.
 */
export function fieldView<T extends object>(
  entries: Record<MachineKey, ResourceEntry<T>>,
  candidates: readonly ScopeComputer[],
  preferred: MachineKey | null,
  present?: (value: T) => boolean,
  editable?: (value: T) => boolean,
  uses?: (value: T) => boolean,
  locked?: ReadonlySet<MachineKey>,
): {
  targets: ScopeComputer[];
  absent: ScopeComputer[];
  readOnly: { computer: ScopeComputer; value: T }[];
  unused: ScopeComputer[];
  answered: { computer: ScopeComputer; value: T }[];
  pending: ScopeComputer[];
  failed: { computer: ScopeComputer; error: ProtoError }[];
  representative: ScopeComputer | null;
} {
  const targets: ScopeComputer[] = [];
  const absent: ScopeComputer[] = [];
  const readOnly: { computer: ScopeComputer; value: T }[] = [];
  const unused: ScopeComputer[] = [];
  const answered: { computer: ScopeComputer; value: T }[] = [];
  const pending: ScopeComputer[] = [];
  const failed: { computer: ScopeComputer; error: ProtoError }[] = [];
  for (const computer of candidates) {
    const entry = entries[computer.key];
    const shown = entry ? shownValue(entry) : null;
    if (shown && present && !present(shown)) {
      absent.push(computer);
      continue;
    }
    if (shown && (locked?.has(computer.key) || (editable && !editable(shown)))) {
      readOnly.push({ computer, value: shown });
      continue;
    }
    if (shown && uses && !uses(shown)) {
      unused.push(computer);
      continue;
    }
    // An administrator's lock is known at hello, even while the settings
    // read is in flight. Never include that computer in a bulk write.
    if (!locked?.has(computer.key)) targets.push(computer);
    for (const state of readState(entry)) {
      if (state === "answered" && shown) answered.push({ computer, value: shown });
      else if (state === "pending") pending.push(computer);
      else if (state === "failed" && entry?.error) failed.push({ computer, error: entry.error });
    }
  }
  const representative =
    answered.find((entry) => entry.computer.key === preferred)?.computer ??
    answered[0]?.computer ??
    null;
  return { targets, absent, readOnly, unused, answered, pending, failed, representative };
}

/**
 * The scoped settings a page shows and changes, for the whole resource or
 * one field of it (`field`). Under All computers the value is the
 * representative's, `mixed` says where the field's computers differ, and
 * `save` writes to every one of them and to no other.
 */
export function useScopedSettings<T extends object>(
  resource: ScopedResource<T>,
  field: FieldSpec<T> = {},
): ScopedSettings<T> {
  const scope = useResolvedSettingsScope();
  const store = storeOf(resource);
  const entries = useSyncExternalStore(
    (listener) => {
      store.listeners.add(listener);
      return () => store.listeners.delete(listener);
    },
    () => store.entries,
    () => store.entries,
  );
  // Which targets have the requests, and the field, as their hellos say:
  // "1" has both, "L" has both but is locked, "f" lacks the field, "0" lacks both.
  const { supports, present, editable, uses, policyKey } = field;
  const supportKey = useApp((state) =>
    scope.targets
      .map((computer) => {
        const slice = sliceFor(computer.key, state);
        if (!slice || !resource.supported(slice, clientFor(computer.key))) return "0";
        if (supports && !supports(slice)) return "f";
        return policyKey && slice.managedPolicy?.locked_settings.includes(policyKey) ? "L" : "1";
      })
      .join(""),
  );
  const { writable, outdated, fieldless, locked } = useMemo(
    () => ({
      writable: scope.targets.filter((_, index) => supportKey[index] !== "0"),
      outdated: scope.targets.filter((_, index) => supportKey[index] === "0"),
      fieldless: scope.targets.filter((_, index) => supportKey[index] === "f"),
      locked: new Set(
        scope.targets.filter((_, index) => supportKey[index] === "L").map(({ key }) => key),
      ),
    }),
    [scope.targets, supportKey],
  );

  // Every writable computer is read again when the page opens and whenever
  // the set of reachable ones changes (a reconnect brings one back). One that
  // is reconnecting keeps the value it has until then.
  useEffect(() => {
    refresh(
      resource,
      writable.filter((computer) => computer.online),
    );
  }, [writable, resource]);

  const candidates = writable.filter((computer) => !fieldless.includes(computer));
  const view = fieldView(
    entries,
    candidates,
    scope.representative?.key ?? null,
    present,
    editable,
    uses,
    locked,
  );
  const representative = view.representative;
  // With no target this device may change, the read-only ones' value shows
  // (disabled), the computer in front's first.
  const readOnlyShown =
    view.readOnly.find((entry) => entry.computer.key === scope.representative?.key) ??
    view.readOnly[0];
  const value =
    view.answered.find((entry) => entry.computer === representative)?.value ??
    (view.targets.length === 0 ? (readOnlyShown?.value ?? null) : null);
  const shown = view.answered.map((entry) => entry.value);
  const targets = view.targets;

  return {
    scope,
    value,
    loading: value === null && view.pending.length > 0,
    error: value === null && view.pending.length === 0 ? (view.failed[0]?.error ?? null) : null,
    outdated,
    writable,
    targets,
    skipped: [...fieldless, ...view.absent],
    unreadable: view.failed.map((entry) => entry.computer),
    readOnly: view.readOnly.map((entry) => entry.computer),
    unused: view.unused,
    canEdit: view.targets.length > 0,
    saving: targets.some((computer) => (entries[computer.key]?.pending.length ?? 0) > 0),
    mixed: (pick) => {
      if (shown.length < 2) return false;
      const first = JSON.stringify(pick(shown[0] as T));
      return shown.some((entry) => JSON.stringify(pick(entry)) !== first);
    },
    save: (change) => saveScoped(resource, targets, change, field),
    reload: () => {
      for (const computer of candidates) void loadScoped(resource, computer.key);
    },
    current: () => (representative ? shownValue(entryOf(store, representative.key)) : null),
  };
}

/**
 * One computer's value of a scoped setting, for a field that is that
 * computer's alone (a path on it): read through its own client, saved on it
 * alone, never written to the others.
 */
export function useComputerSetting<T extends object>(
  resource: ScopedResource<T>,
  computer: ScopeComputer,
  field: FieldSpec<T> = {},
): {
  value: T | null;
  error: ProtoError | null;
  /** A read is on its way. */
  loading: boolean;
  /**
   * Nothing is known yet, and an answer or a refusal is coming: from the first
   * render, before the read has started, and never after a read that failed.
   */
  waiting: boolean;
  saving: boolean;
  save: (change: ScopedChange<T>) => Promise<boolean>;
  /** Reads the computer's value again (Try again). */
  reload: () => void;
} {
  const store = storeOf(resource);
  const entry = useSyncExternalStore(
    (listener) => {
      store.listeners.add(listener);
      return () => store.listeners.delete(listener);
    },
    () => entryOf(store, computer.key),
    () => entryOf(store, computer.key),
  );
  // Read once the computer can answer (its hello named its host, say), and
  // again after a failed read once it can.
  const ready = useApp((state) => {
    const slice = sliceFor(computer.key, state);
    return slice ? resource.supported(slice, clientFor(computer.key)) : false;
  });
  useEffect(() => {
    if (ready) void loadScoped(resource, computer.key);
  }, [resource, computer.key, ready]);
  return {
    value: shownValue(entry),
    error: entry.error,
    loading: entry.loading,
    waiting: ready && entry.base === null && entry.error === null,
    saving: entry.pending.length > 0,
    save: (change) => saveScoped(resource, [computer], change, field),
    reload: () => void loadScoped(resource, computer.key),
  };
}
