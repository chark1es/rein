import { useEffect, useReducer, useRef } from "react";

import { usePrefersReducedMotion } from "./use-media-query";

/**
 * How often the reveal steps, in ms: at most 30 times a second on any
 * display. Each step re-renders the reply's open Markdown block, so pacing it
 * to the display's refresh rate cost 60–120 parses a second (more on a
 * 120 Hz screen) for a typing effect nobody reads that finely.
 */
export const REVEAL_INTERVAL_MS = 34;
/** Share of the backlog each step reveals, and the fewest characters. */
const REVEAL_SHARE = 0.56;
const REVEAL_MIN = 4;
/**
 * Past this an open block is shown as it arrives. Parsing a big open list or
 * fence costs milliseconds, so it is parsed once per delta, not once per step.
 */
export const SNAP_OPEN_BLOCK_CHARS = 2_000;
/** A burst bigger than this is shown at once rather than typed out. */
export const SNAP_BACKLOG_CHARS = 4_000;

/**
 * Whether the reply's last block (text after its last blank line) is at least
 * `SNAP_OPEN_BLOCK_CHARS` long. Looks at that many characters only.
 */
function openBlockIsBig(text: string): boolean {
  if (text.length < SNAP_OPEN_BLOCK_CHARS) return false;
  return text.indexOf("\n\n", text.length - SNAP_OPEN_BLOCK_CHARS) < 0;
}

function snaps(text: string, shown: string): boolean {
  return text.length - shown.length > SNAP_BACKLOG_CHARS || openBlockIsBig(text);
}

/**
 * Reveal streamed text incrementally instead of snapping to every delta.
 *
 * The store still holds the authoritative text; this hook only paces what is
 * painted, a step at most every `REVEAL_INTERVAL_MS`. Catch-up speed is
 * proportional to the backlog, so a burst never lags behind for long, and a
 * big open block or a very large burst shows at once. Reduced motion, and a
 * reply that is not streaming, show the full text immediately, and so does
 * the text already there on mount: a running thread opened, or its row
 * scrolled back, was written before, so only what arrives next is paced.
 */
export function useSmoothText(text: string, enabled = true): string {
  const reduced = usePrefersReducedMotion();
  const immediate = reduced || !enabled;
  // What has been revealed. A ref, so a delta that is shown at once costs
  // one render rather than a render and a state update.
  const shown = useRef(text);
  const target = useRef(text);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [, repaint] = useReducer((count: number) => count + 1, 0);

  useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current);
      timer.current = null;
    },
    [],
  );

  useEffect(() => {
    target.current = text;
    if (immediate || snaps(text, shown.current) || text.length <= shown.current.length) {
      if (timer.current !== null) clearTimeout(timer.current);
      timer.current = null;
      shown.current = text;
      return;
    }
    // The text was replaced rather than extended: reveal it from the start.
    if (!text.startsWith(shown.current)) shown.current = "";
    // A step is already due; it reads the newest text when it runs.
    if (timer.current !== null) return;
    const step = () => {
      timer.current = null;
      const goal = target.current;
      const from = goal.startsWith(shown.current) ? shown.current.length : 0;
      const backlog = goal.length - from;
      if (backlog <= 0) return;
      const next = Math.min(
        goal.length,
        from + Math.max(REVEAL_MIN, Math.ceil(backlog * REVEAL_SHARE)),
      );
      shown.current = goal.slice(0, next);
      repaint();
      if (next < goal.length) timer.current = setTimeout(step, REVEAL_INTERVAL_MS);
    };
    timer.current = setTimeout(step, REVEAL_INTERVAL_MS);
  }, [text, immediate]);

  if (immediate || snaps(text, shown.current)) return text;
  return text.startsWith(shown.current) ? shown.current : "";
}
