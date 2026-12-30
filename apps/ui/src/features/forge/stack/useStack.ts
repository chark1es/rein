import { useCallback, useEffect, useState } from "react";

import type { ForgePrStack, ForgeRepoRef } from "@/gen";
import { hasNoActions } from "../actions/plan";
import { usePrApi } from "../route/usePrRoute";

/**
 * The stack an open pull request belongs to, read again when `signal` changes.
 *
 * A forge or a daemon that knows no stacks gives neither a stack nor an error,
 * and the page then draws nothing.
 */
export function useStack(
  repo: ForgeRepoRef,
  number: number,
  accountId: string | null,
  open: boolean,
  signal: string,
  /** The commit, base and round it is read for: another one's says nothing about it. */
  about = "",
) {
  const api = usePrApi();
  const [read, setRead] = useState<{ stack: ForgePrStack | null; about: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);

  useEffect(() => {
    void signal;
    void nonce;
    if (!open) {
      setRead(null);
      setError(null);
      return;
    }
    let cancelled = false;
    api()
      .prStack(repo, number, accountId)
      .then((next) => {
        if (cancelled) return;
        setRead({ stack: next, about });
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        // A change is confirmed against what is shown, so nothing old stays.
        setRead(null);
        setError(
          hasNoActions(cause) ? null : cause instanceof Error ? cause.message : String(cause),
        );
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, open, signal, about, nonce]);

  const reload = useCallback(() => setNonce((value) => value + 1), []);
  return { stack: read?.stack ?? null, current: read?.about === about, error, reload };
}
