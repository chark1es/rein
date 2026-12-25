import type { ScopedResource } from "@/features/settingsScope/resource";
import type { KeptWorktree, WorktreeCleanupReport, WorktreeKept } from "@/gen";
import { i18n } from "@/lib/i18n";

/** The waits offered; the daemon takes any from 1 to 365 days. */
const DAYS = [7, 14, 30, 90];

/** The waits to offer, with the stored one when it is another. */
export function cleanupDayOptions(stored: number | null): number[] {
  if (stored === null || DAYS.includes(stored)) return DAYS;
  return [...DAYS, stored].sort((a, b) => a - b);
}

/** Turning it on, or waiting less, deletes folders that would have stayed. */
export function cleanupNeedsConfirmation(from: number | null, to: number | null): boolean {
  return to !== null && (from === null || to < from);
}

const REASON_KEY = {
  not_settled: "settings:worktrees.cleanup.reason.notSettled",
  pinned: "settings:worktrees.cleanup.reason.pinned",
  busy: "settings:worktrees.cleanup.reason.busy",
  scheduled: "settings:worktrees.cleanup.reason.scheduled",
  used_recently: "settings:worktrees.cleanup.reason.usedRecently",
  thread_deleted: "settings:worktrees.cleanup.reason.threadDeleted",
  not_restorable: "settings:worktrees.cleanup.reason.notRestorable",
  project: "settings:worktrees.cleanup.reason.project",
  not_merged: "settings:worktrees.cleanup.reason.notMerged",
  merge_unknown: "settings:worktrees.cleanup.reason.mergeUnknown",
  refused: "settings:worktrees.cleanup.reason.refused",
} as const satisfies Record<WorktreeKept, string>;

/**
 * Why a worktree stays, with what git or the forge said. A newer daemon's
 * reason this app does not know reads as a check that refused it.
 */
export function keptReason(kept: Pick<KeptWorktree, "reason" | "detail">): string {
  const reason = i18n.t(REASON_KEY[kept.reason] ?? REASON_KEY.refused);
  return kept.detail ? `${reason} · ${kept.detail}` : reason;
}

/** What the cleanup did on a computer. Read only. */
export const worktreeCleanupResource: ScopedResource<WorktreeCleanupReport> = {
  id: "worktree-cleanup",
  supported: () => true,
  read: async (client) => {
    const response = await client.request({ type: "get_worktree_cleanup" }, { timeoutMs: 15_000 });
    if (response.type !== "worktree_cleanup") throw new Error(response.type);
    return response.report;
  },
  // Nothing saves a report.
  write: (_client, next) => Promise.resolve(next),
};
