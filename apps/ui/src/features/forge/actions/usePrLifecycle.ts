import { useCallback, useEffect, useRef, useState } from "react";

import type { ForgePrLifecycle, ForgeRepoRef } from "@/gen";
import { usePrApi } from "../route/usePrRoute";
import { hasNoActions } from "./plan";

/** How often, and how many times, a forge that is still working it out is asked again. */
const CHECKING_RETRY_MS = 3_000;
const CHECKING_RETRIES = 10;

/**
 * What can be done to a pull request now.
 *
 * It is read again when `signal` changes (the page's own reload, or new check
 * results, either of which can unblock a merge), and a few more times while
 * the forge is still working out whether the merge is allowed.
 */
export function usePrLifecycle(
  repo: ForgeRepoRef,
  number: number,
  accountId: string | null,
  signal: string,
  /** The commit, base and round it is read for: another one's says nothing about it. */
  about = "",
) {
  const api = usePrApi();
  const [read, setRead] = useState<{ lifecycle: ForgePrLifecycle; about: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);
  const retries = useRef(0);

  useEffect(() => {
    void signal;
    void nonce;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    api()
      .prLifecycle(repo, number, accountId)
      .then((next) => {
        if (cancelled) return;
        setRead({ lifecycle: next, about });
        setError(null);
        if (next.merge_blocked !== "checking") {
          retries.current = 0;
        } else if (retries.current < CHECKING_RETRIES) {
          retries.current += 1;
          timer = setTimeout(() => setNonce((value) => value + 1), CHECKING_RETRY_MS);
        }
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        // Controls from an older read could act on something that changed.
        setRead(null);
        setError(
          hasNoActions(cause) ? null : cause instanceof Error ? cause.message : String(cause),
        );
      });
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [api, repo, number, accountId, signal, about, nonce]);

  const reload = useCallback(() => {
    retries.current = 0;
    setNonce((value) => value + 1);
  }, []);
  return {
    lifecycle: read?.lifecycle ?? null,
    current: read?.about === about,
    error,
    reload,
  };
}
