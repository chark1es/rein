/** Diff lines mounted per file before "Show more", as in the IDE's own diff view. */
export const LINE_PAGE = 2_000;
/** Lines kept mounted either side of a commented line past the page. */
const AROUND = 20;

export type LineRange = [start: number, end: number];

/**
 * Which rows of a diff are mounted: the first page, what was asked for since,
 * and a stretch around each row in `pinned`, so a comment near the end of a
 * huge file is there without everything above it.
 */
export function mountedRanges(
  total: number,
  expanded: readonly LineRange[],
  pinned: readonly number[],
): LineRange[] {
  const ranges: LineRange[] = [
    [0, LINE_PAGE],
    ...expanded,
    ...pinned
      .filter((row) => row >= LINE_PAGE)
      .map((row): LineRange => [row - AROUND, row + AROUND + 1]),
  ];
  ranges.sort((a, b) => a[0] - b[0]);
  const merged: LineRange[] = [];
  for (const [start, end] of ranges) {
    if (start >= total) break;
    const last = merged.at(-1);
    if (last && start <= last[1]) last[1] = Math.min(total, Math.max(last[1], end));
    else merged.push([start, Math.min(total, end)]);
  }
  return merged;
}
