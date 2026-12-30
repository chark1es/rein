import { useCallback, useMemo, useState, useSyncExternalStore } from "react";

import type { ForgeFileDiff } from "@/gen";
import { storedSetting } from "@/lib/storedSetting";
import { fileFingerprint } from "./fingerprint";

/**
 * Files marked as viewed, kept on this device. Each is remembered by what its
 * diff showed, not by name alone, so a later change to it is noticed.
 */
type ViewedPr = { at: number; files: Record<string, string> };
export type ViewedPrs = Record<string, ViewedPr>;

export const VIEWED_KEY = "rein.pr-viewed.v1";
/** Files kept across every pull request; the least recently used go first. */
export const MAX_VIEWED_FILES = 4_000;

export function parseViewed(raw: string | null): ViewedPrs {
  const prs: ViewedPrs = {};
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!value || typeof value !== "object" || Array.isArray(value)) return prs;
    for (const [key, entry] of Object.entries(value as Record<string, Partial<ViewedPr> | null>)) {
      if (!entry || typeof entry.at !== "number" || !entry.files) continue;
      const files = Object.entries(entry.files).filter(([, print]) => typeof print === "string");
      if (files.length > 0) prs[key] = { at: entry.at, files: Object.fromEntries(files) };
    }
  } catch {
    // Unreadable: nothing is marked, which only means looking again.
  }
  return prs;
}

/** Drops the pull requests used longest ago once the files outgrow `max`. */
export function boundViewed(prs: ViewedPrs, max = MAX_VIEWED_FILES): ViewedPrs {
  let left = max;
  const kept: ViewedPrs = {};
  const newest = Object.entries(prs).sort(([, a], [, b]) => b.at - a.at);
  for (const [index, [key, entry]] of newest.entries()) {
    left -= Object.keys(entry.files).length;
    if (left < 0 && index > 0) break;
    kept[key] = entry;
  }
  return kept;
}

const listeners = new Set<() => void>();
const setting = storedSetting<ViewedPrs>({
  key: VIEWED_KEY,
  read: () => {
    try {
      return parseViewed(window.localStorage.getItem(VIEWED_KEY));
    } catch {
      return {};
    }
  },
  write: (value) => window.localStorage.setItem(VIEWED_KEY, JSON.stringify(value)),
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

/** Test hook: reads storage again, as a new page would. */
export const reloadViewed = () => setting.reload();

export function markViewed(key: string, path: string, print: string | null, now = Date.now()) {
  setting.update((latest) => {
    const files = { ...latest[key]?.files };
    if (print === null) delete files[path];
    else files[path] = print;
    const next = { ...latest };
    if (Object.keys(files).length > 0) next[key] = { at: now, files };
    else delete next[key];
    return boundViewed(next);
  });
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export type ViewedState = "unseen" | "viewed" | "changed";

export type ViewedFiles = {
  state: (file: ForgeFileDiff) => ViewedState;
  /** Stays the same function while the pull request and its commit do; so does `setOpen`. */
  set: (file: ForgeFileDiff, viewed: boolean) => void;
  /** A viewed file folds away until someone opens it again. */
  folded: (file: ForgeFileDiff) => boolean;
  setOpen: (path: string, open: boolean) => void;
};

export function useViewedFiles(key: string, revision: string): ViewedFiles {
  const prints = useSyncExternalStore(subscribe, setting.get, setting.get)[key]?.files;
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());

  const setOpen = useCallback((path: string, open: boolean) => {
    setOpened((current) => {
      if (current.has(path) === open) return current;
      const next = new Set(current);
      if (open) next.add(path);
      else next.delete(path);
      return next;
    });
  }, []);

  // Told apart from the rest, so marking one file redraws that file only.
  const set = useCallback(
    (file: ForgeFileDiff, viewed: boolean) => {
      setOpen(file.path, false);
      markViewed(key, file.path, viewed ? fileFingerprint(file, revision) : null);
    },
    [key, revision, setOpen],
  );

  return useMemo(() => {
    const state = (file: ForgeFileDiff): ViewedState => {
      const print = prints && Object.hasOwn(prints, file.path) ? prints[file.path] : undefined;
      if (print === undefined) return "unseen";
      return print === fileFingerprint(file, revision) ? "viewed" : "changed";
    };
    return {
      state,
      set,
      folded: (file) => state(file) === "viewed" && !opened.has(file.path),
      setOpen,
    };
  }, [revision, prints, opened, set, setOpen]);
}
