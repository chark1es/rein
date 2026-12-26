/**
 * What Android's Back closes before it goes anywhere (ADR-260).
 *
 * `MainActivity` asks the page first (`window.__reinBack()`): true means the
 * press closed something, or was refused by something open, and nothing else
 * may happen. Only on false does the shell walk the history or leave the app.
 *
 * Sheets, dialogs, menus and pickers need nothing here: Back reaches them as
 * the Escape they already close on, newest first, so one that asks before
 * discarding still asks. Anything else that covers or takes over the screen
 * registers itself with {@link useBackLayer}.
 */
import { useEffect } from "react";

import { useLatest } from "@/hooks/use-latest";

type BackWindow = Window & { __reinBack?: () => boolean };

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

/** Lets the Android shell ask. An older shell never does. */
export function bootBackButton(): void {
  (window as BackWindow).__reinBack = closeTopLayer;
}
