import { useEffect, useReducer, useSyncExternalStore } from "react";

import { LINK_GRACE_MS, linkDownAt, onPageShown, pageShownAt } from "@/lib/client/linkDown";
import { useApp } from "./appStore";

/**
 * Whether the time `at` has come; re-renders the moment it does. Null and
 * `Infinity` never come.
 */
export function useReached(at: number | null): boolean {
  const [tick, rearm] = useReducer((count: number) => count + 1, 0);
  const reached = at !== null && Date.now() >= at;
  // `tick` re-arms a timer that fired a moment early.
  // biome-ignore lint/correctness/useExhaustiveDependencies: tick re-runs it on purpose
  useEffect(() => {
    if (at === null || reached || !Number.isFinite(at)) return;
    const timer = setTimeout(rearm, Math.max(0, at - Date.now()));
    return () => clearTimeout(timer);
  }, [at, reached, tick]);
  return reached;
}

/**
 * Whether the computer in front counts as out of reach on screen (ADR-297):
 * at once when the client gave up (`offline`), and only once a drop has lasted
 * {@link LINK_GRACE_MS} while rein is reconnecting. A blip changes nothing, and
 * neither does a first connect that is still under way. Only for what is shown
 * or offered: what a request does is the client's to decide.
 */
export function useLinkDown(): boolean {
  useSyncExternalStore(onPageShown, pageShownAt, pageShownAt);
  return useReached(useApp((state) => linkDownAt(state.connection, LINK_GRACE_MS)));
}
