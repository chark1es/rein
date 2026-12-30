/**
 * Which thread-group dialog is open (ADR-145): **Add to group…** (or Move)
 * for some threads, **Rename group…** for a group, or the confirmation
 * **Unpin group** asks for with "Confirm before unpinning" on. Opened from menus,
 * the palette and the group heading; drawn by `ThreadGroupDialogs`, which
 * the shell mounts once.
 */
import { useSyncExternalStore } from "react";
import { type OfFront, ofFront, whileFront } from "@/lib/store/pageOwner";

export type GroupDialog =
  | { kind: "assign"; ids: string[] }
  | { kind: "rename"; groupId: string }
  | { kind: "unpin"; groupId: string }
  | null;

let open: OfFront<NonNullable<GroupDialog>> | null = null;
const listeners = new Set<() => void>();

function set(next: GroupDialog): void {
  open = next && ofFront(next);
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

/** Asks before **Unpin group** unpins every pinned thread in a group. */
export function openGroupUnpin(groupId: string): void {
  set({ kind: "unpin", groupId });
}

export function closeGroupDialog(): void {
  set(null);
}

/** Closes `dialog` once its save came through, and none that was opened since. */
export function closeSavedDialog(dialog: GroupDialog): void {
  if (open?.value === dialog) set(null);
}

export function useGroupDialog(): GroupDialog {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => whileFront(open),
    () => whileFront(open),
  );
}
