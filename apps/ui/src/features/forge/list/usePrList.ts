import { useCallback, useEffect, useRef, useState } from "react";

import type { ForgePrFilter, ForgePrSummary, ForgeRepoRef } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { listKey, mayNotRead, type PrMemory } from "../pageMemory";
import { type ReadSource, sameSource } from "../reads";
import { prKey } from "../review/fingerprint";
import { repoKey } from "../route/choice";
import type { PrRoute } from "../route/usePrRoute";
import type { PrList } from "./listView";

/** A refused read that nobody waits for any more, with what it was asked with. */
export type LateRefusal = {
  memory: PrMemory;
  era: number;
  account: string | null;
  repo: ForgeRepoRef;
};

type Rows = {
  /** The list these rows are of. */
  of: string;
  prs: ForgePrSummary[];
  pages: number;
  hasMore: boolean;
  /** What they were read with; null from memory. Those carry no action (ADR-298). */
  read: ReadSource | null;
};

const none = (of: string): Rows => ({ of, prs: [], pages: 0, hasMore: false, read: null });

function filterFor(list: PrList, branch: string | null): ForgePrFilter {
  switch (list) {
    case "mine":
      return { type: "mine" };
    case "review":
      return { type: "review_requested" };
    case "branch":
      return branch ? { type: "by_branch", branch } : { type: "open" };
    default:
      return { type: "open" };
  }
}

/** Adds a page. A pull request that moved between two pages is listed once. */
function withPage(rows: ForgePrSummary[], page: ForgePrSummary[]): ForgePrSummary[] {
  const seen = new Set(rows.map((pr) => prKey(pr.repo, pr.number)));
  return [...rows, ...page.filter((pr) => !seen.has(prKey(pr.repo, pr.number)))];
}

/**
 * One repository's pull requests, page by page.
 *
 * Rows belong to one account on one computer and leave with it before anything
 * else is read. Within that, a refresh reads as many pages as are on screen and
 * replaces them at once, so the list keeps its length and its place.
 */
export function usePrList({
  memory,
  route,
  repo,
  list,
  branch,
  active,
  session,
  round,
  refusals,
  source: live,
  onRefused,
  interrupted,
}: {
  /** What was read through the route's computer; null while it is not connected. */
  memory: PrMemory | null;
  route: PrRoute;
  repo: ForgeRepoRef | null;
  list: PrList;
  /** The branch `list` asks for, when it is that one. */
  branch: string | null;
  /** On screen. A list behind a pull request is read again once that closes. */
  active: boolean;
  /** The connection's read: nothing is asked before the first one. */
  session: number;
  /** Bumped to read again. */
  round: number;
  /** How often access was refused on this page, by whichever read. */
  refusals: number;
  /** What a read that starts now is made with. */
  source: () => ReadSource;
  /**
   * The forge refused the account here: nothing it read may stay, anywhere. `late`
   * is a refusal of a read that this list does not wait for any more.
   */
  onRefused: (late?: LateRefusal) => void;
  /** Whether the connection cut a failed read off, so it is read again by itself. */
  interrupted: () => boolean;
}) {
  const { status, id: accountId } = route.account;
  const { access, api, away } = route;
  const name = repo ? repoKey(repo) : "";
  const source = listKey(accountId, name, [route.machine, status]);
  const key = listKey(accountId, name, [route.machine, status, list, branch]);
  const recall = (): Rows | null => {
    const known = status === "ready" ? memory?.lists.get(key) : undefined;
    return known ? { of: key, ...known, read: null } : null;
  };

  const [rows, setRows] = useState<Rows>(() => recall() ?? none(key));
  const [pending, setPending] = useState<"list" | "more" | null>(repo ? "list" : null);
  const [error, setError] = useState<{ message: string; more: boolean } | null>(null);
  const [at, setAt] = useState({ key, source, access, memory, refusals });
  if (
    at.key !== key ||
    at.access !== access ||
    // A computer that is gone for now leaves its rows; another client does not.
    (memory !== null && at.memory !== memory)
  ) {
    const same = at.source === source && at.access === access && memory === at.memory;
    setAt({ key, source, access, memory: memory ?? at.memory, refusals });
    setRows(recall() ?? (same ? { ...rows, read: null } : none(key)));
    setError(null);
    setPending(repo ? "list" : null);
  } else if (at.refusals !== refusals) {
    // The error of the read that was refused stays, if it was the list's.
    setAt({ ...at, refusals });
    setRows(none(key));
  }

  /** Counts the reads, so one that was replaced lands nowhere. */
  const read = useRef(0);
  const shown = useLatest(rows);
  const asked = useLatest({ repo, live, onRefused, memory });

  useEffect(() => {
    void round;
    void access;
    const { repo: target, memory: kept } = asked.current;
    if (!target) {
      setPending(null);
      return;
    }
    if (status !== "ready") {
      setPending(status === "reading" ? "list" : null);
      return;
    }
    if (session === 0) return;
    if (!active) {
      setPending((current) => (current === "list" ? null : current));
      return;
    }
    read.current += 1;
    const own = read.current;
    const from = asked.current.live();
    const replaced = () => own !== read.current || from.era !== asked.current.live().era;
    const depth = shown.current.of === key ? Math.max(1, shown.current.pages) : 1;
    setPending("list");
    // Every page of one computer: another can be in front before the next is asked for.
    const reader = api();
    void (async () => {
      let prs: ForgePrSummary[] = [];
      let pages = 0;
      let hasMore = true;
      try {
        while (hasMore && pages < depth) {
          const page = await reader.listPrs(target, filterFor(list, branch), pages + 1, accountId);
          if (replaced()) return;
          pages += 1;
          prs = withPage(prs, page.prs);
          hasMore = page.hasMore;
        }
        setRows({ of: key, prs, pages, hasMore, read: from });
        setError(null);
        setPending(null);
      } catch (cause) {
        if (replaced()) {
          if (kept && mayNotRead(cause)) {
            asked.current.onRefused({
              memory: kept,
              era: from.era,
              account: accountId,
              repo: target,
            });
          }
          return;
        }
        // The connection cut it off: it is read again once that is back. Until
        // then rows stay as they are, and a page without any says what is wrong.
        if (!away && interrupted() && shown.current.prs.length > 0) return;
        const gone = mayNotRead(cause);
        // Rows of another filter only stood in while this one was read.
        if (gone || shown.current.of !== key) setRows(none(key));
        setError({ message: cause instanceof Error ? cause.message : String(cause), more: false });
        setPending(null);
        if (gone) asked.current.onRefused();
      }
    })();
    return () => {
      // Another read may have started since: that one is not this cleanup's.
      if (own === read.current) read.current += 1;
    };
  }, [
    api,
    status,
    accountId,
    access,
    list,
    branch,
    key,
    active,
    session,
    round,
    away,
    interrupted,
  ]);

  // A page of Load more is no longer the last read of the effect above, whose cleanup
  // then leaves it alone: once this list is gone, it lands nowhere either.
  useEffect(
    () => () => {
      read.current += 1;
    },
    [],
  );

  // Rows count for the client and the account that read them, and for no other.
  const now = live();
  const fresh = rows.read !== null && sameSource(rows.read, now);
  useEffect(() => {
    if (fresh) memory?.keepList(rows.of, rows);
  }, [rows, memory, fresh]);

  const change = useCallback((next: (prs: ForgePrSummary[]) => ForgePrSummary[]) => {
    setRows((current) => ({ ...current, prs: next(current.prs) }));
  }, []);

  const loadMore = async () => {
    if (!repo || pending !== null || !fresh || !rows.hasMore) return;
    read.current += 1;
    const own = read.current;
    const from = live();
    const replaced = () =>
      own !== read.current || shown.current.of !== key || from.era !== asked.current.live().era;
    setPending("more");
    try {
      const page = await api().listPrs(repo, filterFor(list, branch), rows.pages + 1, accountId);
      if (replaced()) return;
      setRows((current) => ({
        ...current,
        prs: withPage(current.prs, page.prs),
        pages: current.pages + 1,
        hasMore: page.hasMore,
      }));
      setError(null);
    } catch (cause) {
      if (replaced()) {
        if (memory && mayNotRead(cause)) {
          asked.current.onRefused({ memory, era: from.era, account: accountId, repo });
        }
        return;
      }
      const gone = mayNotRead(cause);
      if (gone) setRows(none(key));
      setError({ message: cause instanceof Error ? cause.message : String(cause), more: !gone });
      if (gone) asked.current.onRefused();
    }
    setPending(null);
  };

  return {
    rows: rows.prs,
    hasMore: rows.hasMore,
    fresh,
    /**
     * For an action on these rows: captures what it goes through now, and gives
     * that out for as long as the rows are what this page's account may act on.
     */
    guard: () => {
      const { read: from } = rows;
      const at = { api: api() };
      return () => (from !== null && sameSource(from, asked.current.live()) ? at : null);
    },
    /** `list` while the rows are read (again), `more` while a page is added. */
    pending,
    error,
    key,
    change,
    loadMore,
  };
}

export type PrListState = ReturnType<typeof usePrList>;
