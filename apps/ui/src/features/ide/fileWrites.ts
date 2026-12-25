import type { FsWriteConflict, FsWriteResult } from "@/gen";
import { clientSource, toProtoError } from "@/lib/client/errors";

/**
 * The writes to each file, by host, workspace and path.
 *
 * What was sent is kept apart from what the daemon acknowledged: until the
 * answer is there the disk may hold either text, and the person can type, undo,
 * close the tab or leave the IDE meanwhile. So this belongs to the file, not to
 * the view that asked.
 */

/** What a file on disk held when it was last read or written. */
export type DiskBase = { savedContent: string; etag: string | null };

/** How a write ended. Neither: one before it was refused, so it was not sent. */
export type WriteEnd = { landed: DiskBase | null; conflict: FsWriteConflict | null };

type FileWrites = {
  /**
   * The newest write, which waits for those before it. It resolves to what the
   * disk holds afterwards, or to null when it was refused.
   */
  newest: Promise<DiskBase | null> | null;
  /** Texts that were sent and never answered for: the disk may hold any. */
  lost: string[];
  /** The file changed on disk while a write was out. */
  changed: boolean;
};

const files = new Map<string, FileWrites>();

function forget(file: string, writes: FileWrites): void {
  if (!writes.newest && writes.lost.length === 0 && !writes.changed) files.delete(file);
}

/** Whether a write to the file is out. */
export function isWriting(file: string): boolean {
  return (files.get(file)?.newest ?? null) !== null;
}

/** Whether it is unknown what the disk holds: a write is out, or its answer never came. */
export function isUnsettled(file: string): boolean {
  return isWriting(file) || (files.get(file)?.lost.length ?? 0) > 0;
}

/** Waits until no write to the file is out. */
export async function writesEnded(file: string): Promise<void> {
  for (let newest = files.get(file)?.newest; newest; newest = files.get(file)?.newest) {
    await newest;
    // The write removes itself in the same turn.
    await Promise.resolve();
  }
}

/**
 * Notes a change on disk while a write is out, which may be that write or
 * somebody else's after it. False when none is out: look at the file now.
 */
export function noteChange(file: string): boolean {
  const writes = files.get(file);
  if (!writes?.newest) return false;
  writes.changed = true;
  return true;
}

/** Whether the file has to be looked at again, now that its writes ended. */
export function takeChange(file: string): boolean {
  const writes = files.get(file);
  if (!writes?.changed || writes.newest) return false;
  writes.changed = false;
  forget(file, writes);
  return true;
}

/**
 * A read said what the disk holds (null: no file). True when that is a text
 * that was sent and never answered for.
 */
export function learnDisk(file: string, content: string | null): boolean {
  const writes = files.get(file);
  if (!writes) return false;
  const ours = content !== null && writes.lost.includes(content);
  writes.lost = [];
  forget(file, writes);
  return ours;
}

/**
 * Whether a failed request may still have been carried out: the daemon's own
 * refusal says it was not, a lost connection says nothing.
 */
function mayHaveLanded(error: unknown): boolean {
  return clientSource(toProtoError(error)) !== null;
}

/**
 * Runs one write to a file after any write to it that is still out, based on
 * what that one left on disk: two quick saves are two edits of one file, not a
 * conflict with oneself. A write that was refused (a conflict the person now
 * decides on) takes the ones behind it with it.
 */
export async function writeInTurn(
  file: string,
  start: DiskBase,
  content: string,
  send: (etag: string | null) => Promise<FsWriteResult>,
): Promise<WriteEnd> {
  const writes = files.get(file) ?? { newest: null, lost: [], changed: false };
  files.set(file, writes);
  const before = writes.newest;
  let base = start;
  const attempt = async (): Promise<WriteEnd> => {
    if (before) {
      const landed = await before;
      if (!landed) return { landed: null, conflict: null };
      base = landed;
      // The one before wrote the same text.
      if (base.savedContent === content && writes.lost.length === 0) {
        return { landed: base, conflict: null };
      }
    }
    let result: FsWriteResult;
    try {
      result = await send(base.etag);
      const found = result.conflict;
      if (found && found.current_content !== null && writes.lost.includes(found.current_content)) {
        // Not somebody else's file: a write of ours that landed unanswered.
        result = await send(found.current_etag);
      }
    } catch (error) {
      if (mayHaveLanded(error)) writes.lost.push(content);
      throw error;
    }
    writes.lost = [];
    if (result.conflict) return { landed: null, conflict: result.conflict };
    base = { savedContent: content, etag: result.etag };
    return { landed: base, conflict: null };
  };
  const writing = attempt();
  const newest = writing.then(
    (end) => end.landed,
    () => base,
  );
  writes.newest = newest;
  try {
    return await writing;
  } finally {
    if (writes.newest === newest) {
      writes.newest = null;
      forget(file, writes);
    }
  }
}
