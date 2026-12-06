import { Code2Icon, FileDigitIcon } from "lucide-react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { collapseDiff, computeDiff, type DiffLine, type DiffRow } from "@/features/ide/diff";
import { diffBaseline, diffSummary } from "@/features/ide/diffNotes";
import { renderTokens, useDiffTokens } from "@/features/ide/highlight";
import type { FsDiff } from "@/gen";
import { cn } from "@/lib/utils";

function firstHunk(rows: DiffRow[]): DiffRow[] {
  const second = rows.findIndex((row, index) => index > 0 && row.kind === "hunk");
  return second < 0 ? rows : rows.slice(0, second);
}

/** One file in the right panel's diff stream. */
export function FileDiff({
  path,
  diff,
  added,
  removed,
  loading,
  onOpen,
  compact = false,
  bare = false,
}: {
  path: string;
  diff: FsDiff | null;
  added: number;
  removed: number;
  loading: boolean;
  onOpen: () => void;
  /** The phone sheet shows the first hunk; the full stream stays on desktop. */
  compact?: boolean;
  /** The phone sheet labels the file itself, so skip the sticky header. */
  bare?: boolean;
}) {
  const { t } = useTranslation(["thread", "ide"]);
  const tokens = useDiffTokens(path, diff?.before ?? null, diff?.after ?? null);
  const lineTokens = (row: DiffLine) =>
    row.kind === "removed"
      ? tokens.before?.[(row.oldLine ?? 0) - 1]
      : tokens.after?.[(row.newLine ?? 0) - 1];
  // No earlier side to compare: no rows and no counts, only the reason.
  const unknownBaseline = diff !== null && diffBaseline(diff) === "unavailable";
  const flat = useMemo(
    () => (diff && !unknownBaseline ? computeDiff(diff.before ?? "", diff.after ?? "") : []),
    [diff, unknownBaseline],
  );
  // The IDE pane's words for what the lines do not show: why there are none
  // (endings only, an empty file, nothing changed), and a line-ending change
  // beside the hunks that are drawn.
  const summary =
    diff && !diff.binary && !diff.too_large ? diffSummary(diff, flat, diff.old_path ?? null) : null;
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
  const split = path.lastIndexOf("/");
  const directory = split >= 0 ? path.slice(0, split + 1) : "";
  const name = split >= 0 ? path.slice(split + 1) : path;

  return (
    <div className="q-dfile">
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
              onClick={onOpen}
            >
              <Code2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        </div>
      )}
      {loading && !diff ? (
        <LoadingState label={t("changes.diff.loading")} bodyClassName="q-hunk q-hunk-skel">
          {["46%", "72%", "58%", "80%", "38%"].map((width) => (
            <div key={width} className="q-hunk-skel-line">
              <Skeleton width={18} height={8} />
              <Skeleton width={width} height={8} />
            </div>
          ))}
        </LoadingState>
      ) : diff && !diff.binary && rows.length > 0 ? (
        <div
          className="q-hunk"
          style={{ font: "12px/18px var(--mono)", background: "var(--bg-sunk)" }}
        >
          {summary?.endings ? <div className="hh">{summary.endings}</div> : null}
          {rows.map(({ key, row }) =>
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
        </div>
      ) : (
        <div className="q-hunk">
          <div className="hh">
            {(unknownBaseline ? summary?.empty?.join(" ") : null) ??
              diff?.note ??
              summary?.empty?.join(" ") ??
              t("changes.diff.collapsed", { count: added + removed })}
          </div>
        </div>
      )}
    </div>
  );
}
