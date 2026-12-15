import type { Project } from "@/gen";
import type { MachineKey } from "@/lib/store/machines";

/**
 * "Add project…" in the new-thread chooser opens the ordinary Add project
 * dialog and, once a project is added, continues into a new thread there.
 *
 * The add names its own project ([`markAdded`]): a clone started for the new
 * thread that finishes while the dialog shows it (including one that only
 * reopened a project already listed), or the project an "Open folder" or
 * "New folder" add returned. Nothing is inferred from the projects list, so a
 * project another device adds meanwhile is never opened. When the dialog
 * closes, the chooser continues into the named project, or, with none,
 * gives up; "Continue in background" gives up at once (the clone's toast
 * offers "Start a thread" instead). The draft opens on the computer the
 * project was added on (ADR-134), whatever is in front once the dialog
 * closes; `closeAddProject` continues it through `continueInto`.
 */
export type PendingAdd = {
  /** The project this add finished with, while the dialog showed it. */
  added: Project | null;
  /** The computer it was added on, when the adder knew it. */
  machine?: MachineKey | null;
  /**
   * Opens the draft in the added project (`moveDraftAfterAdd`): it takes
   * along the group the draft had when "Add project…" was chosen, or the
   * person's choice to start outside it (ADR-145).
   */
  continueInto: ContinueInto;
  /**
   * The Add project opening this add belongs to (`bindPendingAdd`). Only
   * that opening's close continues it; any other opening drops it.
   */
  opening?: number;
};

/** Opens the new thread's draft in the project an add named. */
export type ContinueInto = (added: {
  host: string;
  workspace: string;
  machine: MachineKey | null;
}) => boolean;

/**
 * The one "Add project…" that should continue into a new thread, wherever it
 * was chosen (the chooser, the inbox start screen). Module state, so the
 * chooser (always mounted) can finish what the start screen began, and the
 * clone store can tell a clone started for a new thread from any other.
 */
let pending: PendingAdd | null = null;

/** "Add project…" was chosen to start a thread: continue once one is added. */
export function beginAddThenThread(continueInto: ContinueInto): void {
  pending = { added: null, continueInto };
}

/** The add waiting to continue into a new thread, if any. */
export function pendingAdd(): PendingAdd | null {
  return pending;
}

/**
 * Add project opened as `opening`: an add begun for a new thread and not yet
 * bound belongs to it. One already bound to an earlier opening is over (that
 * opening closed), so it is dropped: a later, separate add never continues
 * into a new thread.
 */
export function bindPendingAdd(opening: number): void {
  if (!pending) return;
  if (pending.opening === undefined) pending.opening = opening;
  else if (pending.opening !== opening) pending = null;
}

/** The pending add finished with `project` on `machine` while the dialog showed it. */
export function markAdded(project: Project, machine: MachineKey | null = null): void {
  if (!pending) return;
  pending.added = project;
  pending.machine = machine;
}

/** Ends the wait (it continued, was given up, or `which` is no longer current). */
export function clearPendingAdd(which?: PendingAdd): void {
  if (which === undefined || pending === which) pending = null;
}
