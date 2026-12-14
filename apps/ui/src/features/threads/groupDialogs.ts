/**
 * Which thread-group dialog is open (ADR-145): **Add to group…** (or Move)
 * for some threads, or **Rename group…** for a group. Opened from menus,
 * the palette and the group heading; drawn by `ThreadGroupDialogs`, which
 * the shell mounts once.
 */
import { useSyncExternalStore } from "react";

export type GroupDialog =
  | { kind: "assign"; ids: string[] }
  | { kind: "rename"; groupId: string }
  | null;

let open: GroupDialog = null;
const listeners = new Set<() => void>();

function set(next: GroupDialog): void {
  open = next;
  for (const listener of [...listeners]) listener();
}

/** Opens Add to group (or Move to group) for threads named by merged-list ids. */
export function openGroupAssign(ids: readonly string[]): void {
  if (ids.length > 0) set({ kind: "assign", ids: [...ids] });
}

/** Opens Rename group for a group. */
export function openGroupRename(groupId: string): void {
  set({ kind: "rename", groupId });
}

export function closeGroupDialog(): void {
  set(null);
}

export function useGroupDialog(): GroupDialog {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => open,
    () => open,
  );
}
