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

/** Records what a git status of `threadId` said; null when its folder is there. */
export function noteMissingWorktree(threadId: string, worktree: MissingWorktree | null): void {
  if (worktree === null && !missing.has(threadId)) return;
  if (worktree) missing.set(threadId, worktree);
  else missing.delete(threadId);
  for (const listener of listeners) listener();
}

export function useMissingWorktree(threadId: string): MissingWorktree | null {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => missing.get(threadId) ?? null,
    () => null,
  );
}

/** Whether the setup of the thread's worktree is held back: it is a fork's. */
export function useSetupHeld(threadId: string): boolean {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => held.has(threadId),
    () => false,
  );
}
