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
) {
  const api = usePrApi();
  const [stack, setStack] = useState<ForgePrStack | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);

  useEffect(() => {
    void signal;
    void nonce;
    if (!open) {
      setStack(null);
      setError(null);
      return;
    }
    let cancelled = false;
    api()
      .prStack(repo, number, accountId)
      .then((next) => {
        if (cancelled) return;
        setStack(next);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        // A change is confirmed against what is shown, so nothing old stays.
        setStack(null);
        setError(
          hasNoActions(cause) ? null : cause instanceof Error ? cause.message : String(cause),
        );
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, open, signal, nonce]);

  const reload = useCallback(() => setNonce((value) => value + 1), []);
  return { stack, error, reload };
}
