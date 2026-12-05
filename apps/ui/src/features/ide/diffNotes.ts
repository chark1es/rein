import type { FsDiff } from "@/gen";
import { i18n } from "@/lib/i18n";
import { type DiffLine, type LineEnding, lineEndings } from "./diff";

/**
 * The words a diff pane shows when the lines alone do not tell the story: a
 * line-ending change the comparison ignores, or a body with nothing to draw.
 * The IDE pane and the Changes panel share them, so the same file never reads
 * "No changes" in one place and "Collapsed · 0 lines" in the other.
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
 * What the body says in place of lines, or `null` when there are changed lines
 * to show. A file that appeared or went away empty is a change, not "No
 * changes"; a rename that kept its lines says so.
 */
export function emptyDiffText(
  diff: FsDiff,
  lines: DiffLine[],
  renamedFrom: string | null = null,
): string | null {
  if (lines.some((line) => line.kind !== "context")) return null;
  if (diff.before === null && diff.after !== null) return i18n.t("ide:diff.emptyAdded");
  if (diff.after === null && diff.before !== null) return i18n.t("ide:diff.emptyDeleted");
  if (renamedFrom) return i18n.t("ide:diff.renamedOnly", { path: renamedFrom });
  return lineEndingNote(diff, lines) ?? i18n.t("ide:diff.noChanges");
}
