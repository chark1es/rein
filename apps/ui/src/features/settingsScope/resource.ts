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
 */

import { useEffect, useMemo, useSyncExternalStore } from "react";

import type { ProtoError } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatList, i18n } from "@/lib/i18n";
import { clientFor, type MachineSlice, pushToast, sliceFor, useApp } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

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
};

type Store<T> = {
  entries: Record<MachineKey, ResourceEntry<T>>;
  listeners: Set<() => void>;
};

const stores = new Map<string, Store<object>>();
let nextWrite = 1;
let nextRead = 1;

function storeOf<T extends object>(resource: ScopedResource<T>): Store<T> {
  let store = stores.get(resource.id);
  if (!store) {
    store = { entries: {}, listeners: new Set() };
    stores.set(resource.id, store);
  }
  return store as unknown as Store<T>;
}

const EMPTY: ResourceEntry<never> = {
  base: null,
  pending: [],
  loading: false,
  error: null,
  source: null,
  read: 0,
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
  patchEntry(store, key, () => ({ loading: true, read }));
  const current = () => entryOf(store, key).read === read && clientFor(key) === client;
  try {
    const value = await resource.read(client, key);
    if (!current()) return;
    patchEntry(store, key, () => ({ base: value, loading: false, error: null, source: client }));
  } catch (error) {
    if (!current()) return;
    patchEntry(store, key, () => ({ loading: false, error: toProtoError(error), source: client }));
  }
}

/** Reads every target again, as a page does when it opens and on reconnect. */
function refresh<T extends object>(
  resource: ScopedResource<T>,
  targets: readonly ScopeComputer[],
): void {
  for (const computer of targets) void loadScoped(resource, computer.key);
}

/**
 * Writes `patch` to each target, side by side, on top of each one's own
 * value. Answers whether every target stored it; a computer that refused is
 * named in one notice while the others keep the change.
 */
export async function saveScoped<T extends object>(
  resource: ScopedResource<T>,
  targets: readonly ScopeComputer[],
  change: Partial<T> | ((current: T) => Partial<T>),
): Promise<boolean> {
  // A change worked out from each computer's own value (a field nested in an
  // object, say): applied to what is shown now, then to the fresh read.
  const patchFor = (value: T | null): Partial<T> =>
    typeof change === "function" ? (value ? change(value) : {}) : change;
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
      patchEntry(store, computer.key, (latest) => ({
        pending: [...latest.pending, { id, patch: patchFor(shownValue(latest)) }],
      }));
      try {
        // Built on what the computer stores now, never on a copy read before
        // another device changed it.
        const base = resource.partial
          ? (entryOf(store, computer.key).base ?? (await resource.read(client, computer.key)))
          : await resource.read(client, computer.key);
        const patch = patchFor(base);
        const stored = await resource.write(client, { ...base, ...patch }, patch, computer.key);
        patchEntry(store, computer.key, (latest) => ({
          base: stored,
          error: null,
          source: client,
          pending: latest.pending.filter((write) => write.id !== id),
        }));
        resource.saved?.(computer.key, stored);
      } catch (error) {
        patchEntry(store, computer.key, (latest) => ({
          pending: latest.pending.filter((write) => write.id !== id),
        }));
        failed.push({ computer, error: toProtoError(error) });
      }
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

export type ScopedSettings<T extends object> = {
  scope: ResolvedSettingsScope;
  /** The values the page shows: the representative computer's. `null` while none has answered. */
  value: T | null;
  /** Whether nothing has answered yet. */
  loading: boolean;
  /** A read that failed on the representative, with nothing to show. */
  error: ProtoError | null;
  /** Targets too old for these settings; they are left out of reads and writes. */
  outdated: ScopeComputer[];
  /** Targets that read and write these settings. */
  writable: ScopeComputer[];
  /** Writable targets whose read failed, with nothing read before: named in the page's note. */
  unreadable: ScopeComputer[];
  /** A write is on its way to at least one computer. */
  saving: boolean;
  /** Whether the writable computers disagree on what `pick` reads. */
  mixed: (pick: (value: T) => unknown) => boolean;
  save: (change: Partial<T> | ((current: T) => Partial<T>)) => Promise<boolean>;
  reload: () => void;
  /** The representative's value as the store holds it this moment, newer than this render. */
  current: () => T | null;
};

/**
 * The scoped settings a page shows and changes. Under All computers the
 * value is the representative's, `mixed` says where the computers differ,
 * and `save` writes to every one of them.
 */
export function useScopedSettings<T extends object>(
  resource: ScopedResource<T>,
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
  // Which targets have the requests, as their hellos say.
  const supportKey = useApp((state) =>
    scope.targets
      .map((computer) => {
        const slice = sliceFor(computer.key, state);
        const supported = slice && resource.supported(slice, clientFor(computer.key));
        return `${computer.key}:${supported ? 1 : 0}`;
      })
      .join(","),
  );
  const { writable, outdated } = useMemo(() => {
    const supported = new Set(
      supportKey
        .split(",")
        .filter((entry) => entry.endsWith(":1"))
        .map((entry) => entry.slice(0, -2)),
    );
    return {
      writable: scope.targets.filter((computer) => supported.has(computer.key)),
      outdated: scope.targets.filter((computer) => !supported.has(computer.key)),
    };
  }, [scope.targets, supportKey]);

  // Every writable computer is read again when the page opens and whenever
  // the set of reachable ones changes (a reconnect brings one back).
  useEffect(() => {
    refresh(resource, writable);
  }, [writable, resource]);

  const representative =
    writable.find((computer) => computer.key === scope.representative?.key) ?? writable[0] ?? null;
  const representativeEntry = representative ? entries[representative.key] : undefined;
  const value = representativeEntry ? shownValue(representativeEntry) : null;
  const shown = writable
    .map((computer) => entries[computer.key])
    .map((entry) => (entry ? shownValue(entry) : null))
    .filter((entry): entry is T => entry !== null);

  return {
    scope,
    value,
    loading: value === null && writable.some((computer) => !entries[computer.key]?.error),
    error: value === null ? (representativeEntry?.error ?? null) : null,
    outdated,
    writable,
    unreadable: writable.filter((computer) => {
      const entry = entries[computer.key];
      return entry?.error != null && entry.base === null;
    }),
    saving: writable.some((computer) => (entries[computer.key]?.pending.length ?? 0) > 0),
    mixed: (pick) => {
      if (shown.length < 2) return false;
      const first = JSON.stringify(pick(shown[0] as T));
      return shown.some((entry) => JSON.stringify(pick(entry)) !== first);
    },
    save: (change) => saveScoped(resource, writable, change),
    reload: () => refresh(resource, writable),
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
): {
  value: T | null;
  error: ProtoError | null;
  saving: boolean;
  save: (change: Partial<T> | ((current: T) => Partial<T>)) => Promise<boolean>;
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
    saving: entry.pending.length > 0,
    save: (change) => saveScoped(resource, [computer], change),
  };
}

/**
 * Which writable computers take one field (a daemon too old for it does not),
 * so the field is written only where it works and the rest are named.
 */
export function useFieldTargets(
  scoped: Pick<ScopedSettings<object>, "writable">,
  supports: (slice: MachineSlice) => boolean,
): { targets: ScopeComputer[]; skipped: ScopeComputer[] } {
  const signature = useApp((state) =>
    scoped.writable
      .map((computer) => {
        const slice = sliceFor(computer.key, state);
        return slice && supports(slice) ? "1" : "0";
      })
      .join(""),
  );
  return useMemo(
    () => ({
      targets: scoped.writable.filter((_, index) => signature[index] === "1"),
      skipped: scoped.writable.filter((_, index) => signature[index] !== "1"),
    }),
    [scoped.writable, signature],
  );
}
