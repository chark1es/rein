import type { Mark } from "blobatar/internal";

/** Steps along a curve: enough to place its edge within a tenth of a unit. */
const STEPS = 16;

/** A point of a Bézier curve of any degree, on one axis. */
function along(points: readonly number[], t: number): number {
  let row = points;
  while (row.length > 1) {
    const from = row;
    row = from.slice(1).map((to, i) => (from[i] ?? to) * (1 - t) + to * t);
  }
  return row[0] ?? 0;
}

/**
 * The middle of what a face's marks paint. Many seeds draw a lopsided shape or
 * one with a bump on a side, so it is rarely the middle of the drawing's grid.
 * Reads the absolute commands the library writes: M, L, H, V, Q, C and Z.
 */
export function faceCenter(marks: readonly Mark[]): { x: number; y: number } {
  const xs: number[] = [];
  const ys: number[] = [];
  for (const mark of marks) {
    if (mark.kind === "circle") {
      xs.push(mark.cx - mark.r, mark.cx + mark.r);
      ys.push(mark.cy - mark.r, mark.cy + mark.r);
      continue;
    }
    let x = 0;
    let y = 0;
    for (const [, command, rest = ""] of mark.d.matchAll(/([MLHVQC])([^A-Z]*)/g)) {
      const values = (rest.match(/-?[\d.]+/g) ?? []).map(Number);
      const toX = command === "V" ? [] : values.filter((_, i) => command === "H" || i % 2 === 0);
      const toY = command === "H" ? [] : values.filter((_, i) => command === "V" || i % 2 === 1);
      if (command === "Q" || command === "C") {
        // A curve bulges between its ends, though not as far as its control points.
        for (let step = 1; step < STEPS; step++) {
          xs.push(along([x, ...toX], step / STEPS));
          ys.push(along([y, ...toY], step / STEPS));
        }
      }
      x = toX.at(-1) ?? x;
      y = toY.at(-1) ?? y;
      xs.push(x);
      ys.push(y);
    }
  }
  return {
    x: (Math.min(...xs) + Math.max(...xs)) / 2,
    y: (Math.min(...ys) + Math.max(...ys)) / 2,
  };
}
