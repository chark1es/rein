import { useSyncExternalStore } from "react";

import type { MissingWorktree } from "@/gen";

/**
 * The threads whose worktree is gone (ADR-264), as their last git status said.
 *
 * The header's git button reads that status on the desktop and the strip above
 * the composer shows it, so one read serves both.
 */
const missing = new Map<string, MissingWorktree>();
const listeners = new Set<() => void>();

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
