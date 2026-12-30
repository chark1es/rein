import { type PointerEvent, useCallback, useEffect, useRef } from "react";

import { useLatest } from "@/hooks/use-latest";

/** How long a finger stays on a row before it is a press and not the start of a scroll. */
export const ROW_PRESS_MS = 50;

/**
 * Says which row is being pressed, before the click that opens it: at once for a
 * mouse, and for a finger or pen that stays down. A pointer that only rests on a
 * row says nothing, because reading a pull request makes the computer watch its
 * checks for half an hour.
 */
export function useRowIntent<T>(onIntent: (row: T) => void, onLeave: () => void) {
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latest = useLatest({ onIntent, onLeave });
  const clear = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  }, []);
  useEffect(() => clear, [clear]);
  const leave = () => {
    clear();
    latest.current.onLeave();
  };
  return (row: T) => ({
    onPointerDown: (event: PointerEvent) => {
      if (event.button !== 0) return;
      clear();
      if (event.pointerType === "mouse") {
        onIntent(row);
        return;
      }
      timer.current = setTimeout(() => {
        timer.current = null;
        latest.current.onIntent(row);
      }, ROW_PRESS_MS);
    },
    onPointerLeave: leave,
    onPointerCancel: leave,
  });
}
