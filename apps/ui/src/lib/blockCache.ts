import type { ReactElement } from "react";

/**
 * Finished Markdown blocks kept as the elements they rendered to (ADR-295).
 *
 * Going back to a thread, or scrolling a reply back into the virtualized
 * stream, mounts its blocks again, and parsing them again cost as much as the
 * first time. An element says what to draw, not where: each mount still makes
 * its own DOM and state, and components read their thread from context. Least
 * recently used blocks go first, bounded by count and by the source's
 * characters.
 */
const MAX_ENTRIES = 2_000;
export const BLOCK_CACHE_CHARS = 300_000;

const blocks = new Map<string, ReactElement>();
let chars = 0;

/**
 * The element for a finished block: kept from before, or `render`'s, kept from
 * now on. `kind` names everything besides the text that shapes the element.
 */
export function keptBlock(kind: string, text: string, render: () => ReactElement): ReactElement {
  const key = `${kind}\u0000${text}`;
  const kept = blocks.get(key);
  if (kept !== undefined) {
    // Most recently used last.
    blocks.delete(key);
    blocks.set(key, kept);
    return kept;
  }
  const element = render();
  // One block larger than the whole budget is not kept.
  if (key.length > BLOCK_CACHE_CHARS) return element;
  blocks.set(key, element);
  chars += key.length;
  for (const oldest of blocks.keys()) {
    if (blocks.size <= MAX_ENTRIES && chars <= BLOCK_CACHE_CHARS) break;
    blocks.delete(oldest);
    chars -= oldest.length;
  }
  return element;
}

/** Lets every block go: the phone is short of memory. */
export function clearBlockCache(): void {
  blocks.clear();
  chars = 0;
}

export function blockCacheSize(): { entries: number; chars: number } {
  return { entries: blocks.size, chars };
}
