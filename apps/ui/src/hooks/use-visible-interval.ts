import { useEffect, useRef } from "react";

import { visibleInterval } from "@/lib/visibleInterval";

/**
 * Calls `tick` every `ms` while the page is visible and `enabled`; see
 * {@link visibleInterval}. The latest `tick` is always the one called.
 */
export function useVisibleInterval(tick: () => void, ms: number, enabled = true): void {
  const latest = useRef(tick);
  latest.current = tick;
  useEffect(() => {
    if (!enabled) return;
    return visibleInterval(() => latest.current(), ms);
  }, [ms, enabled]);
}
