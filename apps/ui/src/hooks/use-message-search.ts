import { useEffect, useState } from "react";
import type { ThreadSearchHit } from "@/gen";
import { getClient } from "@/lib/store/appStore";
import { isEmptyQuery, parseSearchQuery } from "@/lib/threadSearch";

/** How long typing must pause before the daemon is asked. */
export const MESSAGE_SEARCH_DELAY_MS = 180;

export type MessageSearch = { hits: ThreadSearchHit[]; loading: boolean };

const NONE: MessageSearch = { hits: [], loading: false };

/**
 * Message text and linked pull requests matching `query`, from the daemon's
 * `search_threads` (ADR-110). A daemon that predates it, or a failed read,
 * gives no hits: the palette still lists threads matched by their own
 * fields, so nothing is claimed that was not searched.
 */
export function useMessageSearch(query: string, enabled: boolean): MessageSearch {
  const [result, setResult] = useState<MessageSearch>(NONE);
  useEffect(() => {
    const trimmed = query.trim();
    if (!enabled || isEmptyQuery(parseSearchQuery(trimmed))) {
      setResult(NONE);
      return;
    }
    let live = true;
    setResult((current) => ({ hits: current.hits, loading: true }));
    const timer = setTimeout(() => {
      getClient()
        .request({ type: "search_threads", query: trimmed, limit: 20 })
        .then((response) => {
          if (live) setResult({ hits: response.hits, loading: false });
        })
        .catch(() => {
          if (live) setResult(NONE);
        });
    }, MESSAGE_SEARCH_DELAY_MS);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [query, enabled]);
  return result;
}
