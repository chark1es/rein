import { useCallback, useEffect, useRef, useState } from "react";
import type { ProtoErrorCode, ThreadSearchHit } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient, useApp } from "@/lib/store/appStore";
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

/** Whether `client` still reaches the computer it did; one before the first hello is that one. */
function isSame(client: ReinClient, computer: number | undefined): boolean {
  return !computer || client.computer === computer;
}

/** How a daemon refuses a request it does not know. */
const UNKNOWN: ReadonlySet<ProtoErrorCode> = new Set<ProtoErrorCode>([
  "invalid_request",
  "unsupported",
  "not_implemented",
]);

type State = Omit<MessageSearch, "searchOlder"> & {
  next: number | undefined;
  /** The connection these hits came by, and the computer it reached: `next` is a place there. */
  client: ReinClient | null;
  computer: number | undefined;
};

const NONE: State = {
  query: "",
  hits: [],
  loading: false,
  more: false,
  failed: false,
  next: undefined,
  client: null,
  computer: undefined,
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
 *
 * They belong to one computer too. When another one answers at that address, its hits
 * and its cursor are over, and the words typed for it go to the new one only when the
 * person asks again (`failed`).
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
    // Typed for the computer of now, not for one that answers there before typing pauses.
    const client = getClient();
    const { computer } = client;
    const timer = setTimeout(() => {
      collectMessageHits((request) => client.request(request, { computer }), trimmed, {
        live: () => live() && isSame(client, computer),
      })
        .then(({ hits, next, failed }) => {
          if (!live()) return;
          const more = next !== undefined;
          setState({
            query: trimmed,
            hits,
            loading: false,
            more,
            failed,
            next,
            client,
            // Asked before the first hello, it was for whoever answered that.
            computer: computer || client.computer,
          });
        })
        .catch(() => {
          if (live()) setState({ ...NONE, query: trimmed, failed: true, client, computer });
        });
    }, MESSAGE_SEARCH_DELAY_MS);
    return () => {
      generation.current += 1;
      clearTimeout(timer);
    };
  }, [trimmed, enabled]);

  const searchOlder = useCallback(() => {
    const last = stateRef.current;
    const isMoved = last.client !== null && !isSame(last.client, last.computer);
    const current = isMoved
      ? { ...NONE, query: last.query, failed: true, client: last.client }
      : last;
    if (current.loading || (current.next === undefined && !current.failed)) return;
    const mine = generation.current;
    const live = () => generation.current === mine;
    const client = current.client ?? getClient();
    const { computer } = client;
    // Until it answers these are its hits: none.
    setState({ ...current, loading: true, client, computer });
    collectMessageHits((request) => client.request(request, { computer }), current.query, {
      before: current.next,
      seen: new Set(current.hits.map((hit) => hit.thread_id)),
      live: () => live() && isSame(client, computer),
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
          computer,
        });
      })
      .catch(() => {
        if (live()) setState({ ...current, loading: false, failed: true, client, computer });
      });
  }, []);

  // Drawn again as the connection's hello lands.
  const isMoved = useApp(() => state.client !== null && !isSame(state.client, state.computer));
  const { next: _next, client: _client, computer: _computer, ...result } = state;
  if (!enabled || isEmptyQuery(parseSearchQuery(trimmed))) {
    return { ...NONE, query: trimmed, searchOlder };
  }
  // A render can run before the effect clears an earlier query's hits.
  if (result.query !== trimmed) return { ...NONE, query: trimmed, loading: true, searchOlder };
  if (isMoved) return { ...NONE, query: trimmed, failed: true, searchOlder };
  return { ...result, searchOlder };
}
