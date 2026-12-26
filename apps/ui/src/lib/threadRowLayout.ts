/**
 * What a sidebar thread row shows on its second line, chosen per device
 * (T3's customizable thread rows, ADR-112). The status always shows: it is
 * what the row is for. Everything else can be turned off to keep rows calm.
 */
import { useSyncExternalStore } from "react";
import { storedSetting } from "@/lib/storedSetting";

export const THREAD_ROW_ITEMS = ["project", "branch", "pullRequest", "provider"] as const;
export type ThreadRowItem = (typeof THREAD_ROW_ITEMS)[number];
export type ThreadRowLayout = Readonly<Record<ThreadRowItem, boolean>>;

export const THREAD_ROW_LAYOUT_KEY = "rein.sidebar.rowItems";

export const DEFAULT_THREAD_ROW_LAYOUT: ThreadRowLayout = {
  project: true,
  branch: true,
  pullRequest: true,
  provider: true,
};

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function storage(): StorageLike | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** Reads the saved layout; an unknown or damaged value falls back per item. */
export function readThreadRowLayout(store: StorageLike | null = storage()): ThreadRowLayout {
  try {
    const raw = store?.getItem(THREAD_ROW_LAYOUT_KEY);
    if (!raw) return DEFAULT_THREAD_ROW_LAYOUT;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return DEFAULT_THREAD_ROW_LAYOUT;
    const saved = parsed as Partial<Record<string, unknown>>;
    const layout = { ...DEFAULT_THREAD_ROW_LAYOUT };
    for (const item of THREAD_ROW_ITEMS) {
      if (typeof saved[item] === "boolean") layout[item] = saved[item] as boolean;
    }
    return layout;
  } catch {
    return DEFAULT_THREAD_ROW_LAYOUT;
  }
}

const listeners = new Set<() => void>();

// Another tab's change is kept, and reaches this one (`storedSetting`).
const stored = storedSetting<ThreadRowLayout>({
  key: THREAD_ROW_LAYOUT_KEY,
  read: () => readThreadRowLayout(),
  write: (value) => storage()?.setItem(THREAD_ROW_LAYOUT_KEY, JSON.stringify(value)),
  onChange: () => {
    layout = stored.get();
    for (const listener of listeners) listener();
  },
});

let layout: ThreadRowLayout = stored.get();

/** What rows show now, a choice storage refused included. */
export function getThreadRowLayout(): ThreadRowLayout {
  return layout;
}

export function setThreadRowItem(item: ThreadRowItem, shown: boolean): void {
  // A refused write still applies for this session.
  stored.update((latest) => ({ ...latest, [item]: shown }));
}

export function resetThreadRowLayout(): void {
  for (const item of THREAD_ROW_ITEMS) setThreadRowItem(item, DEFAULT_THREAD_ROW_LAYOUT[item]);
}

/** Reloads from storage (tests). */
export function reloadThreadRowLayout(): void {
  stored.reload();
}

export function useThreadRowLayout(): ThreadRowLayout {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => layout,
    () => DEFAULT_THREAD_ROW_LAYOUT,
  );
}
