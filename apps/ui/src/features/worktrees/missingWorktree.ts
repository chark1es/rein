import { useSyncExternalStore } from "react";

import type { GitThreadStatus, MissingWorktree } from "@/gen";

/**
 * The threads whose worktree is gone (ADR-264), as their last git status said.
 *
 * The header's git button reads that status on the desktop and the strip above
 * the composer shows it, so one read serves both.
 */
const missing = new Map<string, MissingWorktree>();
/** The threads whose worktree holds a fork's code that was not set up (ADR-266). */
const held = new Set<string>();
const listeners = new Set<() => void>();

/** Records what a git status of `threadId` said about its worktree. */
export function noteWorktreeStatus(threadId: string, status: GitThreadStatus): void {
  noteMissingWorktree(threadId, status.missing_worktree ?? null);
  const holds = status.setup_held === true;
  if (holds === held.has(threadId)) return;
  if (holds) held.add(threadId);
  else held.delete(threadId);
  for (const listener of listeners) listener();
}

/** A Restore of one thread's worktree: on its way, or why the last one failed. */
export type RestoreAttempt = { restoring: boolean; error: string | null };

/** Kept by thread, not by the strip: another thread's strip never shows it. */
const attempts = new Map<string, RestoreAttempt>();

export function noteRestore(threadId: string, attempt: RestoreAttempt | null): void {
  if (attempt) attempts.set(threadId, attempt);
  else attempts.delete(threadId);
  for (const listener of listeners) listener();
}

export function restoreAttempt(threadId: string): RestoreAttempt | null {
  return attempts.get(threadId) ?? null;
}

/** Records what a git status of `threadId` said; null when its folder is there. */
export function noteMissingWorktree(threadId: string, worktree: MissingWorktree | null): void {
  if (worktree === null && !missing.has(threadId)) return;
  // It went again: how the last Restore ended is not about this time.
  if (worktree && !missing.has(threadId) && !attempts.get(threadId)?.restoring) {
    attempts.delete(threadId);
  }
  if (worktree) missing.set(threadId, worktree);
  else missing.delete(threadId);
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useMissingWorktree(threadId: string): MissingWorktree | null {
  return useSyncExternalStore(
    subscribe,
    () => missing.get(threadId) ?? null,
    () => null,
  );
}

/** Whether the setup of the thread's worktree is held back: it is a fork's. */
export function useSetupHeld(threadId: string): boolean {
  return useSyncExternalStore(
    subscribe,
    () => held.has(threadId),
    () => false,
  );
}

export function useRestoreAttempt(threadId: string): RestoreAttempt | null {
  return useSyncExternalStore(
    subscribe,
    () => restoreAttempt(threadId),
    () => null,
  );
}
