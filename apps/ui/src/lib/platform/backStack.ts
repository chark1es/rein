/**
 * What Back closes before it goes anywhere (ADR-260).
 *
 * Sheets, dialogs, menus and pickers need nothing here: Back reaches them as
 * the Escape they already close on, newest first, so one that asks before
 * discarding still asks. Anything else that covers or takes over the screen,
 * a detail shown in place of its list included, registers itself with
 * {@link useBackLayer}. Where Back goes once nothing is open is `goBack.ts`'s.
 */
import { useEffect } from "react";

import { useLatest } from "@/hooks/use-latest";

const layers: (() => void)[] = [];

/** Puts `close` on top of what Back closes; returns how to take it off again. */
export function pushBackLayer(close: () => void): () => void {
  layers.push(close);
  return () => {
    const at = layers.lastIndexOf(close);
    if (at >= 0) layers.splice(at, 1);
  };
}

/** While `open`, Back calls `close` instead of leaving the page. */
export function useBackLayer(open: boolean, close: () => void): void {
  const latest = useLatest(close);
  useEffect(() => {
    if (!open) return;
    return pushBackLayer(() => latest.current());
  }, [open]);
}

/** Closes the newest open layer. False when nothing is open. */
export function closeTopLayer(): boolean {
  // Sent to the document without bubbling on to the window: the popup layers
  // listen on the document and mark the event as taken, while the page's own
  // Escape shortcuts (Settings goes to the inbox) and a focused terminal,
  // which Back must not trigger, never see it.
  const press = new KeyboardEvent("keydown", { key: "Escape", code: "Escape", cancelable: true });
  document.dispatchEvent(press);
  if (press.defaultPrevented) return true;
  const close = layers.at(-1);
  if (!close) return false;
  close();
  return true;
}

/** An open popup, as the UI SDK and the lazy dialogs' own frame draw one. */
const POPUPS =
  ':is([role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]):is([data-open], [aria-modal="true"])';

/**
 * Whether {@link closeTopLayer} would likely find something to close, without
 * closing it. For showing that Back is possible, never for deciding it.
 */
export function hasOpenLayer(): boolean {
  return layers.length > 0 || document.querySelector(POPUPS) !== null;
}

let holds = 0;

/**
 * While the caller is on screen, Back closes popups but leaves the page where
 * it is: the screen must be answered (a device waiting for approval, ADR-121).
 */
export function useBackHold(): void {
  useEffect(() => {
    holds += 1;
    return () => {
      holds -= 1;
    };
  }, []);
}

export function backHeld(): boolean {
  return holds > 0;
}
