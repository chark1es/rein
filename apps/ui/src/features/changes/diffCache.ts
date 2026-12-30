import type { FsDiff, FsTurnFile, TurnId } from "@/gen";
import { isRetired, onOwnerRetired, ownedKey } from "@/lib/store/pageOwner";
import type { ChangesThread } from "./store";

/**
 * The turn diffs shown lately, so that a card scrolled back into view or a
 * thread opened again starts with its diff and not with a skeleton.
 *
 * The key names the file's bytes on both sides, as the list that asked for the
 * diff knew them. The daemon compares with the file as it is when it reads, so
 * after a later edit an entry can hold newer lines than its key says. It is
 * something to show, never a base for Revert, and the Changes tab reads its
 * files again behind it. One read while an agent worked, or that names another
 * version than the key, is marked `passing`: whoever shows it reads again. A diff
 * against HEAD has no such key and is not kept.
 *
 * An entry belongs to a computer (`pageOwner.ts`) and goes with it.
 */
const ENTRIES_MAX = 60;
/** Characters of both sides together, over all entries. */
const CHARS_MAX = 4_000_000;

type Kept = { diff: FsDiff; passing: boolean };

const entries = new Map<string, Kept>();
let chars = 0;

function size(diff: FsDiff): number {
  return (diff.before?.length ?? 0) + (diff.after?.length ?? 0);
}

onOwnerRetired(() => {
  for (const [key, { diff }] of [...entries]) {
    if (!isRetired(key)) continue;
    entries.delete(key);
    chars -= size(diff);
  }
});

export function turnDiffKey(
  owner: string,
  thread: ChangesThread,
  turnId: TurnId,
  file: Pick<FsTurnFile, "path" | "before_etag" | "after_etag">,
): string {
  return ownedKey(
    owner,
    thread.host,
    thread.workspace_path,
    thread.thread_id,
    turnId,
    file.path,
    file.before_etag,
    file.after_etag,
  );
}

export function rememberTurnDiff(key: string, diff: FsDiff, passing: boolean): void {
  // Asked of a computer that has gone since.
  if (isRetired(key)) return;
  const before = entries.get(key);
  // Read with nothing changing, it is the better witness of what the key names.
  if (before && !before.passing && passing) return;
  if (before) {
    entries.delete(key);
    chars -= size(before.diff);
  }
  // One huge file would push out everything else.
  if (size(diff) > CHARS_MAX / 4) return;
  entries.set(key, { diff, passing });
  chars += size(diff);
  for (const [oldest, old] of entries) {
    if (entries.size <= ENTRIES_MAX && chars <= CHARS_MAX) break;
    entries.delete(oldest);
    chars -= size(old.diff);
  }
}

export function recallTurnDiff(key: string): Kept | null {
  const kept = entries.get(key);
  if (!kept) return null;
  // Used again: the last to go.
  entries.delete(key);
  entries.set(key, kept);
  return kept;
}

/** Forgets every diff; tests share this module. */
export function forgetTurnDiffs(): void {
  entries.clear();
  chars = 0;
}
