import type { Event, FsChangeKind } from "@/gen";

/** One changed path in a watched workspace. */
export type WorkspaceChange = { path: string; change: FsChangeKind };

/** What a watcher event says about one workspace. */
export type WorkspaceChanges = {
  /** The paths that changed, each once. */
  changes: WorkspaceChange[];
  /**
   * The daemon lost some changes in a burst: re-read whatever is shown from
   * this workspace, since `changes` may not name it (ADR-209).
   */
  rescan: boolean;
};

/**
 * Reads a watcher event for `workspace`: a newer daemon's `fs_changed_batch`
 * (about 100 ms of changes, each path once) or an older daemon's single
 * `fs_changed`. `null` for any other event or another workspace.
 */
export function workspaceChanges(event: Event, workspace: string): WorkspaceChanges | null {
  if (event.type === "fs_changed_batch") {
    if (event.workspace !== workspace) return null;
    return { changes: event.changes, rescan: event.rescan };
  }
  if (event.type === "fs_changed") {
    if (event.workspace !== workspace) return null;
    return { changes: [{ path: event.path, change: event.change }], rescan: false };
  }
  return null;
}
