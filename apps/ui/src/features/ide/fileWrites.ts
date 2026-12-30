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

type Write = {
  /** What the disk holds afterwards, or null when it was refused. */
  ended: Promise<DiskBase | null>;
  /** It wrote a tab's own text (see {@link writeInTurn}). */
  own: boolean;
};

type FileWrites = {
  /** The newest write, which waits for those before it. */
  newest: Write | null;
  /** A tab's own texts that were sent and never answered for: the disk may hold any. */
  lost: string[];
  /** Another text (a revert's) was sent and never answered for. */
  doubt: boolean;
  /** The file changed on disk while a write was out. */
  changed: boolean;
};

const files = new Map<string, FileWrites>();

function forget(file: string, writes: FileWrites): void {
  if (!writes.newest && writes.lost.length === 0 && !writes.doubt && !writes.changed) {
    files.delete(file);
  }
}

/** Counts reads begun and writes ended, so that the two can be put in order. */
let clock = 0;
/** For each file, the moment what is known of it dates from. */
const known = new Map<string, number>();

/** The moment a read begins, for {@link isOutdated} and {@link learnDisk}. */
export function readBegins(): number {
  clock += 1;
  return clock;
}

/**
 * Whether a write ended, or a later read was taken, since a read `begun` then:
 * its answer may be the text from before.
 */
export function isOutdated(file: string, begun: number): boolean {
  return begun < (known.get(file) ?? 0);
}

/**
 * A tab's unsaved text came back after a restart. It may have been on its way
 * to the disk then, with nobody left to hear the answer: a file that holds
 * exactly this text is the tab's own save.
 */
export function mayHaveBeenSent(file: string, content: string): void {
  const writes = files.get(file) ?? { newest: null, lost: [], doubt: false, changed: false };
  writes.lost.push(content);
  files.set(file, writes);
}

/** Whether a write to the file is out. */
export function isWriting(file: string): boolean {
  return (files.get(file)?.newest ?? null) !== null;
}

/** Whether it is unknown what the disk holds: a write is out, or its answer never came. */
export function isUnsettled(file: string): boolean {
  const writes = files.get(file);
  return writes !== undefined && (writes.newest !== null || writes.lost.length > 0 || writes.doubt);
}

/** Waits until no write to the file is out. */
export async function writesEnded(file: string): Promise<void> {
  for (let newest = files.get(file)?.newest; newest; newest = files.get(file)?.newest) {
    await newest.ended;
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
 * A read `begun` then said what the disk holds (null: no file). True when that
 * is a tab's own text that was sent and never answered for.
 */
export function learnDisk(file: string, content: string | null, begun: number): boolean {
  known.set(file, Math.max(begun, known.get(file) ?? 0));
  const writes = files.get(file);
  if (!writes) return false;
  const ours = content !== null && writes.lost.includes(content);
  writes.lost = [];
  writes.doubt = false;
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
 * Runs one write to a file after any write to it that is still out.
 *
 * `own` is a tab's own text: a save, or the person's side of a conflict. It is
 * based on what the one before left on disk when that was the tab's own too:
 * two quick saves are two edits of one file, not a conflict with oneself. A
 * write that was refused (a conflict the person now decides on) takes the ones
 * behind it with it.
 *
 * Any other write replaces exactly the text it was asked about: its base never
 * moves, and a save behind it does not take its text for an edit of its own.
 * Either is then refused by the daemon, which compares the base with the disk.
 */
export async function writeInTurn(
  file: string,
  start: DiskBase,
  content: string,
  own: boolean,
  send: (etag: string | null) => Promise<FsWriteResult>,
): Promise<WriteEnd> {
  const writes = files.get(file) ?? { newest: null, lost: [], doubt: false, changed: false };
  files.set(file, writes);
  const before = writes.newest;
  let base = start;
  const attempt = async (): Promise<WriteEnd> => {
    const landed = await before?.ended;
    if (before?.own && own) {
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
      const found = result.conflict?.current_content ?? null;
      if (own && result.conflict && found !== null && writes.lost.includes(found)) {
        // Not somebody else's file: a write of ours that landed unanswered.
        result = await send(result.conflict.current_etag);
      }
    } catch (error) {
      if (mayHaveLanded(error)) {
        if (own) writes.lost.push(content);
        else writes.doubt = true;
      }
      throw error;
    }
    writes.lost = [];
    writes.doubt = false;
    if (result.conflict) return { landed: null, conflict: result.conflict };
    base = { savedContent: content, etag: result.etag };
    return { landed: base, conflict: null };
  };
  const writing = attempt();
  const newest: Write = {
    ended: writing.then(
      (end) => end.landed,
      () => base,
    ),
    own,
  };
  writes.newest = newest;
  try {
    return await writing;
  } finally {
    known.set(file, readBegins());
    if (writes.newest === newest) {
      writes.newest = null;
      forget(file, writes);
    }
  }
}
