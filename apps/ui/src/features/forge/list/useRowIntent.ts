import { type PointerEvent, useCallback, useEffect, useRef } from "react";

import { useLatest } from "@/hooks/use-latest";

/** How long a mouse rests on a row, and a finger stays on it, as in the thread list. */
export const ROW_HOVER_MS = 120;
export const ROW_PRESS_MS = 50;

/**
 * Says which row the person is about to open: a mouse that rests on it, or a
 * finger or pen that stays down. A scroll takes the pointer away first, so
 * passing over a list says nothing. One pointer, so one timer for all rows.
 */
export function useRowIntent<T>(onIntent: (row: T) => void, onLeave: () => void) {
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latest = useLatest({ onIntent, onLeave });
  const clear = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  }, []);
  useEffect(() => clear, [clear]);
  const after = (ms: number, row: T) => {
    clear();
    timer.current = setTimeout(() => {
      timer.current = null;
      latest.current.onIntent(row);
    }, ms);
  };
  const leave = () => {
    clear();
    latest.current.onLeave();
  };
  return (row: T) => ({
    onPointerEnter: (event: PointerEvent) => {
      if (event.pointerType === "mouse") after(ROW_HOVER_MS, row);
    },
    onPointerDown: (event: PointerEvent) => {
      if (event.pointerType !== "mouse" && event.button === 0) after(ROW_PRESS_MS, row);
    },
    onPointerLeave: leave,
    onPointerCancel: leave,
  });
}
