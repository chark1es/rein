import type { GitFileStatus, ServerFrame } from "@/gen";

export type WorkspaceUpdate = Extract<
  ServerFrame,
  { kind: "folder_badges" | "git_status_changed" }
>;
type Listener = (update: WorkspaceUpdate) => void;

// The connection instance identifies the computer, including when two hosts
// use the same workspace path. Release the subscription on client replacement.
const listeners = new WeakMap<object, Map<string, Set<Listener>>>();

export function onWorkspaceUpdate(client: object, workspace: string, listener: Listener) {
  const byPath = listeners.get(client) ?? new Map<string, Set<Listener>>();
  listeners.set(client, byPath);
  const group = byPath.get(workspace) ?? new Set<Listener>();
  byPath.set(workspace, group);
  group.add(listener);
  return () => {
    group.delete(listener);
    if (group.size === 0 && byPath.get(workspace) === group) byPath.delete(workspace);
  };
}

const statuses = new Set<GitFileStatus>([
  "added",
  "modified",
  "deleted",
  "renamed",
  "untracked",
  "conflicted",
  "type_changed",
]);

let serial = 0;

/** Allocate before each fs_list. Apply badges only to the matching request. */
export function nextListingId(): string {
  return String(++serial);
}

export function deliverWorkspaceUpdate(client: object, update: WorkspaceUpdate) {
  if (typeof update.workspace !== "string" || !update.workspace) return;
  if (update.kind === "folder_badges") {
    if (
      typeof update.path !== "string" ||
      typeof update.listing_id !== "string" ||
      !update.listing_id ||
      !Array.isArray(update.badges) ||
      !update.badges.every(
        (pair) =>
          Array.isArray(pair) &&
          pair.length === 2 &&
          typeof pair[0] === "string" &&
          statuses.has(pair[1]),
      )
    ) {
      return;
    }
  } else if (update.kind !== "git_status_changed") return;
  const group = listeners.get(client)?.get(update.workspace);
  if (group) for (const listener of [...group]) listener(update);
}
