/**
 * Thread preferences, per device.
 *
 * Like the terminal theme and notification switches, these live in this
 * device's `localStorage`: they are preferences of the person at this client,
 * not daemon settings. T3 Code keeps the same choices per device (its Working
 * section, unpin confirmation and grouped "boring" sidebar). Readers use the
 * same values through `useSyncExternalStore`.
 */

import { useSyncExternalStore } from "react";

import type { RuntimeMode } from "@/gen";
import type { ShelfSection } from "@/lib/inbox";
import { isRuntimeMode } from "@/lib/runtimeMode";

export type ThreadSettings = {
  /** Permission mode a new thread starts on. */
  defaultPermissionMode: RuntimeMode;
  /** Fold working threads into a Working section (T3's default: on). */
  workingSection: boolean;
  /** Ask before unpinning a thread from its menu (T3's default: off). */
  confirmUnpin: boolean;
  /**
   * Group Active threads into a folder per project (T3's "boring sidebar").
   * Pinned stays above the folders, Snoozed and Settled below, and the
   * Working section is off. Off by default: one list, as in T3.
   */
  groupByProject: boolean;
  /** Which folding sections are open; all closed by default. */
  openSections: Record<ShelfSection, boolean>;
};

export const THREAD_SETTINGS_DEFAULTS: ThreadSettings = {
  defaultPermissionMode: "approval_required",
  workingSection: true,
  confirmUnpin: false,
  groupByProject: false,
  openSections: { working: false, snoozed: false, settled: false },
};

const STORAGE_KEY = "rein.threads";

function flag(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

/** Reads stored settings; a missing or malformed field keeps its default. */
export function coerceThreadSettings(value: unknown): ThreadSettings {
  const defaults = THREAD_SETTINGS_DEFAULTS;
  if (typeof value !== "object" || value === null) {
    return { ...defaults, openSections: { ...defaults.openSections } };
  }
  const candidate = value as Partial<Record<keyof ThreadSettings, unknown>>;
  const open =
    typeof candidate.openSections === "object" && candidate.openSections !== null
      ? (candidate.openSections as Partial<Record<ShelfSection, unknown>>)
      : {};
  return {
    defaultPermissionMode: isRuntimeMode(candidate.defaultPermissionMode)
      ? candidate.defaultPermissionMode
      : defaults.defaultPermissionMode,
    workingSection: flag(candidate.workingSection, defaults.workingSection),
    confirmUnpin: flag(candidate.confirmUnpin, defaults.confirmUnpin),
    groupByProject: flag(candidate.groupByProject, defaults.groupByProject),
    openSections: {
      working: flag(open.working, false),
      snoozed: flag(open.snoozed, false),
      settled: flag(open.settled, false),
    },
  };
}

function read(fallback?: ThreadSettings): ThreadSettings {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return coerceThreadSettings(null);
    return coerceThreadSettings(JSON.parse(raw) as unknown);
  } catch {
    return fallback ?? coerceThreadSettings(null);
  }
}

let current: ThreadSettings = typeof window === "undefined" ? coerceThreadSettings(null) : read();

const listeners = new Set<() => void>();

// A second window can save a default before its storage event gets here.
// Merge against the latest copy, unless this window has an unsaved change.
let unsaved = false;
function update(patch: Partial<ThreadSettings>): void {
  current = { ...(unsaved ? current : read(current)), ...patch };
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(current));
    unsaved = false;
  } catch {
    // Non-fatal: the choice still applies for this session.
    unsaved = true;
  }
  for (const listener of listeners) listener();
}

export function getThreadSettings(): ThreadSettings {
  return current;
}

export function setDefaultPermissionMode(mode: RuntimeMode): void {
  update({ defaultPermissionMode: mode });
}

export function setWorkingSection(workingSection: boolean): void {
  update({ workingSection });
}

export function setConfirmUnpin(confirmUnpin: boolean): void {
  update({ confirmUnpin });
}

export function setGroupByProject(groupByProject: boolean): void {
  update({ groupByProject });
}

export function toggleSection(section: ShelfSection): void {
  update({ openSections: { ...current.openSections, [section]: !current.openSections[section] } });
}

/** Read the latest value even when several storage events are queued. */
export function reloadThreadSettings(): void {
  current = read(current);
  unsaved = false;
  for (const listener of listeners) listener();
}

if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === STORAGE_KEY || event.key === null) reloadThreadSettings();
  });
}

export function useThreadSettings(): ThreadSettings {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => current,
    () => current,
  );
}
