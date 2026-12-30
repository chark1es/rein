import { useCallback, useEffect, useRef, useState } from "react";
import type { ProtoErrorCode, ThreadSearchHit } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";
import { isEmptyQuery, parseSearchQuery } from "@/lib/threadSearch";

/** How long typing must pause before the daemon is asked. */
export const MESSAGE_SEARCH_DELAY_MS = 180;
/** Threads the palette wants from a message search. */
export const MESSAGE_SEARCH_LIMIT = 20;
/**
 * Daemon answers one search follows on its own. Each answer reads at most a
 * bounded slice of the journal (5,000 messages), so a match only in older
 * messages needs the cursor followed; past this many, the person asks for
 * more with "Search older messages".
 */
export const MESSAGE_SEARCH_PAGES = 4;

export type MessageSearch = {
  /** The trimmed query these hits answer; hits for any other query are stale. */
  query: string;
  hits: ThreadSearchHit[];
  loading: boolean;
  /** Older messages were not searched yet: `searchOlder` continues. */
  more: boolean;
  /** The last read failed, the first one included: `searchOlder` tries it again. */
  failed: boolean;
  /** Reads the next pages of older messages for the same query. */
  searchOlder: () => void;
};

type Request = (request: {
  type: "search_threads";
  query: string;
  limit: number;
  before_seq?: number;
}) => Promise<{ hits: ThreadSearchHit[]; next_before_seq?: number }>;

/**
 * Asks the daemon page after page, following `next_before_seq`, until
 * `want` threads are found, the journal is exhausted, `pages` answers were
 * read, or `live()` turns false (the query changed or the palette closed).
 * A thread already in `seen` (from an earlier page or call) is listed once.
 *
 * A page that fails ends the walk without losing what the earlier pages
 * found: `failed` is set and `next` is the failed page's own cursor, so
 * going on asks for that page again rather than one already merged. When
 * the very first page fails, `next` is `before` as given. A daemon from before
 * the search does not know the request: that is no failure to try again.
 */
export async function collectMessageHits(
  request: Request,
  query: string,
  options: {
    before?: number | undefined;
    seen?: ReadonlySet<string>;
    want?: number;
    pages?: number;
    live?: () => boolean;
  } = {},
): Promise<{ hits: ThreadSearchHit[]; next: number | undefined; failed: boolean }> {
  const want = options.want ?? MESSAGE_SEARCH_LIMIT;
  const pages = options.pages ?? MESSAGE_SEARCH_PAGES;
  const live = options.live ?? (() => true);
  const seen = new Set(options.seen);
  const hits: ThreadSearchHit[] = [];
  let next = options.before;
  for (let page = 0; page < pages; page += 1) {
    let response: Awaited<ReturnType<Request>>;
    try {
      response = await request({
        type: "search_threads",
        query,
        limit: MESSAGE_SEARCH_LIMIT,
        ...(next !== undefined ? { before_seq: next } : {}),
      });
    } catch (cause) {
      return { hits, next, failed: !UNKNOWN.has(toProtoError(cause).code) };
    }
    for (const hit of response.hits) {
      if (seen.has(hit.thread_id)) continue;
      seen.add(hit.thread_id);
      hits.push(hit);
    }
    next = response.next_before_seq ?? undefined;
    if (next === undefined || hits.length >= want || !live()) break;
  }
  return { hits, next, failed: false };
}

/** How a daemon refuses a request it does not know. */
const UNKNOWN: ReadonlySet<ProtoErrorCode> = new Set<ProtoErrorCode>([
  "invalid_request",
  "unsupported",
  "not_implemented",
]);

type State = Omit<MessageSearch, "searchOlder"> & {
  next: number | undefined;
  /** The computer these hits are of, which `next` is a place in. */
  client: ReinClient | null;
};

const NONE: State = {
  query: "",
  hits: [],
  loading: false,
  more: false,
  failed: false,
  next: undefined,
  client: null,
};

/**
 * Message text and linked pull requests matching `query`, from the daemon's
 * `search_threads` (ADR-110). A daemon that predates it gives no hits, and a
 * failed read keeps the pages read before it and says `failed`, so the palette
 * never says that nothing matches what was not searched.
 *
 * Hits belong to one query: when the query changes they are dropped at once,
 * never shown under the new one. The daemon's cursor is followed for
 * [`MESSAGE_SEARCH_PAGES`] answers; `more` says older messages remain.
 */
export function useMessageSearch(query: string, enabled: boolean): MessageSearch {
  const trimmed = query.trim();
  const [state, setState] = useState<State>(NONE);
  // Bumped on every new query and on close, so an answer for an earlier one
  // is dropped and its page loop stops.
  const generation = useRef(0);
  const stateRef = useRef(state);
  stateRef.current = state;

  useEffect(() => {
    generation.current += 1;
    const mine = generation.current;
    if (!enabled || isEmptyQuery(parseSearchQuery(trimmed))) {
      setState(NONE);
      return;
    }
    const live = () => generation.current === mine;
    setState({ ...NONE, query: trimmed, loading: true });
    const timer = setTimeout(() => {
      const client = getClient();
      collectMessageHits((request) => client.request(request), trimmed, { live })
        .then(({ hits, next, failed }) => {
          if (!live()) return;
          const more = next !== undefined;
          setState({ query: trimmed, hits, loading: false, more, failed, next, client });
        })
        .catch(() => {
          if (live()) setState({ ...NONE, query: trimmed, failed: true, client });
        });
    }, MESSAGE_SEARCH_DELAY_MS);
    return () => {
      generation.current += 1;
      clearTimeout(timer);
    };
  }, [trimmed, enabled]);

  const searchOlder = useCallback(() => {
    const current = stateRef.current;
    if (current.loading || (current.next === undefined && !current.failed)) return;
    const mine = generation.current;
    const live = () => generation.current === mine;
    setState({ ...current, loading: true });
    const client = current.client ?? getClient();
    collectMessageHits((request) => client.request(request), current.query, {
      before: current.next,
      seen: new Set(current.hits.map((hit) => hit.thread_id)),
      live,
    })
      .then(({ hits, next, failed }) => {
        if (!live()) return;
        setState({
          query: current.query,
          hits: [...current.hits, ...hits],
          loading: false,
          more: next !== undefined,
          failed,
          next,
          client,
        });
      })
      .catch(() => {
        if (live()) setState({ ...current, loading: false, failed: true });
      });
  }, []);

  const { next: _next, client: _client, ...result } = state;
  if (!enabled || isEmptyQuery(parseSearchQuery(trimmed))) {
    return { ...NONE, query: trimmed, searchOlder };
  }
  // A render can run before the effect clears an earlier query's hits.
  if (result.query !== trimmed) return { ...NONE, query: trimmed, loading: true, searchOlder };
  return { ...result, searchOlder };
}
