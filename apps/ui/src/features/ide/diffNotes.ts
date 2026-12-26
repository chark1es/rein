import type { DiffBaseline, FsDiff } from "@/gen";
import { i18n } from "@/lib/i18n";
import { type DiffLine, type LineEnding, lineEndings } from "./diff";

/**
 * The words a diff pane shows when the lines alone do not tell the story: a
 * line-ending change the comparison ignores, or a body with nothing to draw.
 * The IDE pane and the Changes panel both render from `diffSummary`, so the
 * same file never reads one way in one place and another way in the other.
 */

/** "LF", "CRLF" or the word for a file that mixes both. */
function endingLabel(ending: LineEnding): string {
  return ending === "crlf" ? "CRLF" : ending === "lf" ? "LF" : i18n.t("ide:diff.mixedEndings");
}

/**
 * Names a line-ending change, or `null` when no ending changed.
 *
 * When each side uses one kind throughout, the note says which; otherwise
 * (a mixed file whose endings moved around) it counts the unchanged lines whose
 * ending changed, so a swap of CRLF and LF lines is never silent.
 */
export function lineEndingNote(diff: FsDiff, lines: DiffLine[]): string | null {
  const before = lineEndings(diff.before);
  const after = lineEndings(diff.after);
  const changed = lines.reduce((count, line) => count + (line.endingChanged ? 1 : 0), 0);
  if (before !== null && after !== null && before !== after && changed > 0) {
    return i18n.t("ide:diff.lineEndings", {
      before: endingLabel(before),
      after: endingLabel(after),
    });
  }
  if (changed > 0) return i18n.t("ide:diff.lineEndingsLines", { count: changed });
  return null;
}

/**
 * Whether the earlier side existed. A daemon older than 2.3 does not say; a
 * missing `before` then reads as absent, which is what it reported.
 */
export function diffBaseline(diff: FsDiff): DiffBaseline {
  return diff.baseline ?? (diff.before === null ? "absent" : "present");
}

export type DiffSummary = {
  /**
   * When the diff has no changed lines: the sentences that stand in the body
   * instead, in order (what happened to the file, then any line-ending change).
   * `null` when there are lines to draw.
   */
  empty: string[] | null;
  /** A line-ending change to name above the lines, when there are lines. */
  endings: string | null;
};

/**
 * What a pane says about one diff besides its lines.
 *
 * Each fact is said once and none hides another: a rename that also converted
 * its line endings says both; an empty file whose earlier version is not known
 * says that, never that it was added.
 */
export function diffSummary(
  diff: FsDiff,
  lines: DiffLine[],
  renamedFrom: string | null = null,
): DiffSummary {
  const endings = lineEndingNote(diff, lines);
  if (lines.some((line) => line.kind !== "context")) return { empty: null, endings };
  const baseline = diffBaseline(diff);
  const facts: string[] = [];
  if (baseline === "unavailable") facts.push(i18n.t("ide:diff.noBaseline"));
  else if (baseline === "absent" && diff.after !== null) facts.push(i18n.t("ide:diff.emptyAdded"));
  else if (diff.after === null && diff.before !== null) facts.push(i18n.t("ide:diff.emptyDeleted"));
  else if (lines.some((line) => line.whitespaceChanged))
    facts.push(i18n.t("ide:diff.whitespaceOnly"));
  else if (renamedFrom) facts.push(i18n.t("ide:diff.renamedOnly", { path: renamedFrom }));
  if (endings) facts.push(endings);
  // The daemon's note already says why there is nothing to show (a commit that
  // does not touch this path, say); "No changes" under it would repeat it.
  if (facts.length === 0 && !diff.note) facts.push(i18n.t("ide:diff.noChanges"));
  return { empty: facts, endings: null };
}
