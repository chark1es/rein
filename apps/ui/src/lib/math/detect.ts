import { type ClipboardEvent, useSyncExternalStore } from "react";

/**
 * The startup half of math in replies (ADR-149).
 *
 * Only this file is in the startup bundle: a cheap test of whether a block of
 * a reply could hold a formula, and the per-device switch. The scanner and
 * KaTeX load the first time a block passes the test (`markdownMath.ts`,
 * `MathMarkdownBlock.tsx`).
 */

/**
 * Whether `text` could hold a formula: `\(…\)`, `\[…\]`, a ```` ```math ````
 * fence, or a `$` that a later `$` on the same line could close. A closing
 * `$` right after a space never closes (`$5 and $10`), so prices skip the
 * scanner and KaTeX entirely. A `true` here only means "look closer".
 */
export function mayContainMath(text: string): boolean {
  if (text.includes("\\(") || text.includes("\\[")) return true;
  // Only from a run's first mark: tried again from each one, a long run costs
  // its length squared (t3code #63432).
  if (/(?:(?<!`)`{3,}|(?<!~)~{3,})[ \t]*math\b/.test(text)) return true;
  let opened = false;
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index];
    if (char === "\n" || char === "\r") {
      opened = false;
    } else if (char === "$") {
      if (opened && text[index - 1] !== " ") return true;
      opened = true;
    }
  }
  return false;
}

const KEY = "rein.renderMath";

function readSetting(): boolean {
  try {
    return window.localStorage.getItem(KEY) !== "off";
  } catch {
    return true;
  }
}

let renderMath = typeof window === "undefined" ? true : readSetting();
const listeners = new Set<() => void>();

/** Whether replies typeset math on this device (Settings → Appearance). */
export function mathRendering(): boolean {
  return renderMath;
}

export function setMathRendering(next: boolean): void {
  renderMath = next;
  try {
    window.localStorage.setItem(KEY, next ? "on" : "off");
  } catch {
    // Non-fatal: the choice still applies for this session.
  }
  for (const listener of listeners) listener();
}

export function useMathRendering(): boolean {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => renderMath,
    () => true,
  );
}

type CopyHandler = (event: ClipboardEvent<HTMLElement>) => void;
let mathCopyHandler: CopyHandler | null = null;

/**
 * The copy handler for a reply that may hold math. The math chunk installs
 * the real one when it loads (`copy.ts`); until then no formula is on the
 * page, so copying is left to the browser.
 */
export function copyMath(event: ClipboardEvent<HTMLElement>): void {
  mathCopyHandler?.(event);
}

export function setMathCopyHandler(handler: CopyHandler): void {
  mathCopyHandler = handler;
}
