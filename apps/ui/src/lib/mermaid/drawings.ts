/**
 * The part of Mermaid diagrams that loads with the thread view (ADR-272):
 * which blocks are drawn at all, and the drawings made so far. Mermaid itself
 * is reached only through `draw.ts`, imported when a finished block is shown.
 */

/** A finished drawing: a standalone SVG and its size in CSS pixels. */
export type Drawing = { svg: string; width: number; height: number };
export type DrawingTheme = "light" | "dark";

/** Past this a block stays source: far beyond a diagram anybody reads in a reply. */
export const DIAGRAM_MAX_CHARS = 20_000;

/** Whether a block's source is worth handing to Mermaid. */
export function canDraw(source: string): boolean {
  return source.length <= DIAGRAM_MAX_CHARS && source.trim().length > 0;
}

/*
 * Drawing is asynchronous, so without this a row scrolled back into the
 * virtualized stream would show source and then jump to the diagram's height
 * (as `highlightCache.ts` does for colours). `null` is a source Mermaid
 * refused or ran out of time on: it is not tried again this session.
 */
const MAX_ENTRIES = 100;
const MAX_CHARS = 4 * 1024 * 1024;

const entries = new Map<string, Drawing | null>();
let chars = 0;

function sizeOf(key: string, drawing: Drawing | null): number {
  return key.length + (drawing?.svg.length ?? 0);
}

/** The drawing kept for a source, `null` if it cannot be drawn, `undefined` if unknown. */
export function cachedDrawing(source: string, theme: DrawingTheme): Drawing | null | undefined {
  const key = `${theme}\u0000${source}`;
  const drawing = entries.get(key);
  if (drawing === undefined) return undefined;
  // Most recently used last.
  entries.delete(key);
  entries.set(key, drawing);
  return drawing;
}

export function rememberDrawing(
  source: string,
  theme: DrawingTheme,
  drawing: Drawing | null,
): void {
  const key = `${theme}\u0000${source}`;
  const previous = entries.get(key);
  if (previous !== undefined) {
    chars -= sizeOf(key, previous);
    entries.delete(key);
  }
  entries.set(key, drawing);
  chars += sizeOf(key, drawing);
  for (const [oldest, value] of entries) {
    if (entries.size <= MAX_ENTRIES && chars <= MAX_CHARS) break;
    entries.delete(oldest);
    chars -= sizeOf(oldest, value);
  }
}

/** For tests. */
export function clearDrawings(): void {
  entries.clear();
  chars = 0;
}
