import { type RefObject, useLayoutEffect, useRef } from "react";

/**
 * A ref that holds `value` from the latest committed render, for callbacks
 * that outlive the render that made them (timers, observers, replies).
 *
 * The ref is updated in a layout effect, not during render: the React
 * Compiler (ADR-215) refuses a component that writes a ref while rendering.
 * Effects declared after this call, and every passive effect, see the new
 * value.
 */
export function useLatest<T>(value: T): RefObject<T> {
  const ref = useRef(value);
  useLayoutEffect(() => {
    ref.current = value;
  });
  return ref;
}
