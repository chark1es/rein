/**
 * Paging for a long diff.
 *
 * A large new file (a lockfile, a generated bundle) is tens of thousands of
 * rows, and mounting them all at once holds the page for seconds. Every view
 * that draws a diff mounts {@link LINE_PAGE} lines and offers the rest behind
 * "Show more".
 */

/** Diff lines mounted per page; "Show more" adds another page. */
export const LINE_PAGE = 2_000;

/**
 * The first `lines` lines of `rows`, and how many lines that leaves out.
 * `isHeader` marks a row that is no line itself (a hunk header): it is not
 * counted, and it never ends the page without a line under it.
 */
export function firstLines<T>(
  rows: readonly T[],
  isHeader: (row: T) => boolean,
  lines: number,
): { rows: readonly T[]; hidden: number } {
  let shown = 0;
  let end = rows.length;
  let hidden = 0;
  for (const [index, row] of rows.entries()) {
    if (isHeader(row)) continue;
    if (shown < lines) {
      shown += 1;
      if (shown === lines) end = index + 1;
    } else hidden += 1;
  }
  return hidden === 0 ? { rows, hidden } : { rows: rows.slice(0, end), hidden };
}
