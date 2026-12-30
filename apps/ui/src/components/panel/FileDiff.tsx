import { Code2Icon, FileDigitIcon } from "lucide-react";
import { memo, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { collapseDiff, computeDiff, type DiffLine, type DiffRow } from "@/features/ide/diff";
import { diffBaseline, diffSummary } from "@/features/ide/diffNotes";
import { firstLines, LINE_PAGE } from "@/features/ide/diffPages";
import { renderTokens, useDiffTokens } from "@/features/ide/highlight";
import type { FsDiff } from "@/gen";
import { setBounded } from "@/lib/boundedMap";
import { dropWithOwner, isRetired } from "@/lib/store/pageOwner";
import { cn } from "@/lib/utils";

function firstHunk(rows: DiffRow[]): DiffRow[] {
  const second = rows.findIndex((row, index) => index > 0 && row.kind === "hunk");
  return second < 0 ? rows : rows.slice(0, second);
}

const SKELETON_WIDTHS = ["46%", "72%", "58%", "80%", "38%", "64%"];
/** Bars drawn in a placeholder; below them it only keeps its height. */
const SKELETON_BARS = 24;
/** The unchanged lines around one change: four before it, four after. */
const CONTEXT_LINES = 8;

/**
 * As tall as the diff it stands for, from the counts the list already has, so
 * the files below stay where they are when it arrives. A change in several
 * places has more context than this, so it is a floor, not a promise.
 */
function DiffSkeleton({ label, lines, later }: { label: string; lines: number; later: boolean }) {
  // One more for the hunk header.
  const rows = lines + 1;
  // Only its room: hundreds of files off screen need no bars that pulse and no
  // announcement each.
  if (later) return <div className="q-hunk q-hunk-skel" style={{ height: rows * 18 + 12 }} />;
  const bars = Math.min(rows, SKELETON_BARS);
  return (
    <LoadingState label={label} bodyClassName="q-hunk q-hunk-skel">
      {Array.from({ length: bars }, (_, index) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: static placeholder lines
        <div key={index} className="q-hunk-skel-line">
          <Skeleton width={18} height={8} />
          <Skeleton width={SKELETON_WIDTHS[index % SKELETON_WIDTHS.length]} height={8} />
        </div>
      ))}
      {rows > bars ? <div style={{ height: (rows - bars) * 18 }} /> : null}
    </LoadingState>
  );
}

/**
 * How many pages of a long diff were opened, by comparison and file, for as long as
 * the app runs. The place in the stream is kept as well (`use-kept-scroll.ts`), and
 * could not be reached again with only the first page there.
 */
const opened = new Map<string, number>();
const OPENED_MAX = 200;
dropWithOwner(opened);

/** Forgets how far every diff was opened; tests share this module. */
export function forgetOpenedDiffs(): void {
  opened.clear();
}

/**
 * One file in the right panel's diff stream. Memoised: another file's diff
 * landing, or the thread's state changing, does not draw this one again.
 */
export const FileDiff = memo(function FileDiff({
  path,
  diff,
  added,
  removed,
  loading,
  onOpen,
  created = false,
  compact = false,
  bare = false,
  comparison = null,
}: {
  path: string;
  diff: FsDiff | null;
  added: number;
  removed: number;
  /**
   * The diff has not been read yet: it is on its way, or it is read `"later"`,
   * once it nears the view. False with no diff means it could not be read.
   */
  loading: boolean | "later";
  /** Keep it stable, or the memo is for nothing. */
  onOpen: (path: string) => void;
  /** The turn made the file, so its diff has no unchanged lines around it. */
  created?: boolean;
  /** The phone sheet shows the first hunk; the full stream stays on desktop. */
  compact?: boolean;
  /** The phone sheet labels the file itself, so skip the sticky header. */
  bare?: boolean;
  /**
   * What is compared, as an `ownedKey`, where how far a long diff was opened is
   * kept for the next visit.
   */
  comparison?: string | null;
}) {
  const { t } = useTranslation(["thread", "ide"]);
  // Of a file over the read limit one side is missing: the other would read as all
  // removed, or all new.
  const whole = diff?.too_large ? null : diff;
  const tokens = useDiffTokens(path, whole?.before ?? null, whole?.after ?? null);
  const lineTokens = (row: DiffLine) =>
    row.kind === "removed"
      ? tokens.before?.[(row.oldLine ?? 0) - 1]
      : tokens.after?.[(row.newLine ?? 0) - 1];
  // No earlier side to compare: no rows and no counts, only the reason.
  const unknownBaseline = diff !== null && diffBaseline(diff) === "unavailable";
  const flat = useMemo(
    () => (whole && !unknownBaseline ? computeDiff(whole.before ?? "", whole.after ?? "") : []),
    [whole, unknownBaseline],
  );
  // The IDE pane's words for what the lines do not show: why there are none
  // (endings only, an empty file, nothing changed), and a line-ending change
  // beside the hunks that are drawn.
  const summary = whole && !whole.binary ? diffSummary(whole, flat, whole.old_path ?? null) : null;
  const rows = useMemo(() => {
    if (!diff) return [];
    const all = collapseDiff(flat, 4);
    // The sheet previews the first hunk, cut to a few lines so the sheet's
    // footer note stays above the fold.
    return (compact ? firstHunk(all).slice(0, 5) : all).map((row, index) => ({
      key: `${row.kind}-${index}`,
      row,
    }));
  }, [diff, flat, compact]);
  const place = comparison === null ? null : `${comparison}\n${path}`;
  const pagesOf = () => (place === null ? undefined : opened.get(place)) ?? 1;
  const [shown, setShown] = useState(() => ({ place, pages: pagesOf() }));
  // Another comparison of the same file was opened as far as it was.
  const pages = shown.place === place ? shown.pages : pagesOf();
  const showMore = () => {
    setShown({ place, pages: pages + 1 });
    if (place !== null && !isRetired(place)) setBounded(opened, place, pages + 1, OPENED_MAX);
  };
  const page = useMemo(
    () => firstLines(rows, ({ row }) => row.kind === "hunk", pages * LINE_PAGE),
    [rows, pages],
  );
  const changed = added + removed;
  const expected = Math.min(
    changed === 0 ? 0 : changed + (created ? 0 : CONTEXT_LINES),
    // The preview is five rows, its hunk header among them.
    compact ? 4 : pages * LINE_PAGE,
  );
  const split = path.lastIndexOf("/");
  const directory = split >= 0 ? path.slice(0, split + 1) : "";
  const name = split >= 0 ? path.slice(split + 1) : path;

  return (
    <div className="q-dfile" data-diff-path={path} data-scroll-key={path}>
      {bare ? null : (
        <div className="q-dfile-h">
          <FileDigitIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
          <span className="p q-mono">
            <span className="q-faint">{directory}</span>
            {name}
          </span>
          <span className="grow" />
          {unknownBaseline ? null : (
            <span className="q-num q-pm">
              <span className="q-add">+{added}</span> <span className="q-del">−{removed}</span>
            </span>
          )}
          <Tip label={t("changes.openInIde")}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("changes.diff.open", { name })}
              onClick={() => onOpen(path)}
            >
              <Code2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        </div>
      )}
      {loading && !diff ? (
        <DiffSkeleton
          label={t("changes.diff.loading")}
          lines={expected}
          later={loading === "later"}
        />
      ) : diff && !diff.binary && rows.length > 0 ? (
        <div
          className="q-hunk"
          style={{ font: "12px/18px var(--mono)", background: "var(--bg-sunk)" }}
        >
          {summary?.endings ? <div className="hh">{summary.endings}</div> : null}
          {page.rows.map(({ key, row }) =>
            row.kind === "hunk" ? (
              <div key={key} className="hh">
                {`@@ -${row.oldStart},${row.oldCount} +${row.newStart},${row.newCount} @@`}
                {row.context ? ` ${row.context}` : ""}
              </div>
            ) : (
              <div
                key={key}
                className={cn("q-ln", row.kind === "added" && "a", row.kind === "removed" && "d")}
              >
                <span className="n">{row.oldLine ?? ""}</span>
                <span className="n">{row.newLine ?? ""}</span>
                <span className="sg" aria-hidden>
                  {row.kind === "added" ? "+" : row.kind === "removed" ? "−" : " "}
                </span>
                <span className="q-cx">
                  {row.text ? renderTokens(row.text, lineTokens(row)) : " "}
                  {row.noNewline ? <span className="q-nonl">{t("ide:diff.noNewline")}</span> : null}
                </span>
              </div>
            ),
          )}
          {page.hidden > 0 ? (
            <div className="q-diff-more">
              <button type="button" className="q-btn ghost" onClick={showMore}>
                {t("ide:diff.showMore", { count: page.hidden })}
              </button>
            </div>
          ) : null}
        </div>
      ) : (
        <div className="q-hunk">
          <div className="hh">
            {(unknownBaseline ? t("ide:diff.noBaseline") : null) ??
              (diff?.too_large ? t("ide:diff.tooLarge") : null) ??
              diff?.note ??
              summary?.empty?.join(" ") ??
              t("changes.diff.collapsed", { count: added + removed })}
          </div>
        </div>
      )}
    </div>
  );
});
