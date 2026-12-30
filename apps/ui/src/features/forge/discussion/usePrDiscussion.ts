import { useCallback, useEffect, useMemo, useState } from "react";

import type {
  ForgePrReviewTools,
  ForgePrSubject,
  ForgePrSubjectTools,
  ForgePrWrite,
  ForgePrWritten,
  ForgeRepoRef,
} from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { ReinRequestError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { hasNoActions } from "../actions/plan";
import type { ReadStamp } from "../reads";
import { usePrApi } from "../route/usePrRoute";
import { prScope } from "./keptText";

export type PrDiscussion = {
  /** Whose and which pull request, for what is typed on it (`keptText.ts`). */
  scope: readonly string[];
  /** What the account can do; null while unknown, and where it can do nothing. */
  tools: ForgePrReviewTools | null;
  /** What they were read with, where the page says so. */
  read: ReadStamp | null;
  /** Why the last read failed. */
  error: string | null;
  reload: () => void;
  /** The tools of one comment or of the pull request itself. */
  subject: (subject: ForgePrSubject) => ForgePrSubjectTools | null;
  /** Sends one change once. A refusal or a lost answer is thrown. */
  write: (write: ForgePrWrite) => Promise<ForgePrWritten>;
  /** A subject's text on the forge now, or null when it cannot be read. */
  latest: (subject: ForgePrSubject, field: "title" | "body") => Promise<string | null>;
};

const NO_STAMP = () => null;
const ALWAYS = () => true;

const keyOf = (subject: ForgePrSubject) =>
  subject.type === "pull_request" ? subject.type : `${subject.type}:${subject.comment_id}`;

export function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** The forge has something else by now than the page showed. */
export function isConflict(cause: unknown): boolean {
  return cause instanceof ReinRequestError && cause.proto.code === "conflict";
}

/**
 * What can be said and changed in a pull request's discussion, and doing it.
 *
 * Everything goes through the page's computer and names `accountId`, the
 * account the page reads the repository with. Nothing is asked for a null one.
 */
export function usePrDiscussion({
  repo,
  number,
  accountId,
  account = accountId,
  signal,
  stamp = NO_STAMP,
  allow = ALWAYS,
  onWritten,
}: {
  repo: ForgeRepoRef;
  number: number;
  accountId: string | null;
  /** The same account while nothing may be asked yet: what was typed is already there. */
  account?: string | null;
  /** Changes when the page read the pull request or its comments again. */
  signal: string;
  /** What a read that starts now is made with. */
  stamp?: () => ReadStamp | null;
  /** Asked when a change is sent: whether the page has read what it is about. */
  allow?: (write: ForgePrWrite) => boolean;
  /** A change was made; the page should read what it changed. */
  onWritten: (type: ForgePrWrite["type"]) => void;
}): PrDiscussion {
  const api = usePrApi();
  const [tools, setTools] = useState<ForgePrReviewTools | null>(null);
  const [read, setRead] = useState<ReadStamp | null>(null);
  const page = useLatest({ stamp, allow });
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);

  useEffect(() => {
    void signal;
    void nonce;
    if (accountId === null) {
      setTools(null);
      setError(null);
      return;
    }
    let cancelled = false;
    const from = page.current.stamp();
    api()
      .prReviewTools(repo, number, accountId)
      .then((next) => {
        if (cancelled) return;
        setTools(next);
        setRead(from);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        // Controls from an older read could change something that moved on.
        setTools(null);
        setError(hasNoActions(cause) ? null : errorText(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, signal, nonce]);

  const subjects = useMemo(
    () => new Map(tools?.subjects.map((item) => [keyOf(item.subject), item] as const)),
    [tools],
  );
  const reload = useCallback(() => setNonce((value) => value + 1), []);
  const subject = useCallback(
    (wanted: ForgePrSubject) => subjects.get(keyOf(wanted)) ?? null,
    [subjects],
  );
  const write = useCallback(
    async (change: ForgePrWrite) => {
      if (!page.current.allow(change)) throw new Error(i18n.t("pullRequests:notReadYet"));
      try {
        const written = await api().writePr(repo, number, accountId, change);
        onWritten(change.type);
        return written;
      } finally {
        // After a refusal too: something changed, or is not allowed any more.
        reload();
      }
    },
    [api, repo, number, accountId, onWritten, reload],
  );
  const latest = useCallback(
    async (wanted: ForgePrSubject, field: "title" | "body") => {
      try {
        if (wanted.type === "pull_request") {
          const pr = await api().getPr(repo, number, accountId);
          return field === "title" ? pr.summary.title : pr.body;
        }
        const page = await api().comments(repo, number, accountId);
        const comments =
          wanted.type === "comment"
            ? page.comments
            : page.threads.flatMap((thread) => thread.comments);
        return comments.find((item) => item.comment_id === wanted.comment_id)?.body ?? null;
      } catch {
        return null;
      }
    },
    [api, repo, number, accountId],
  );

  const scope = useMemo(() => prScope(account, repo, number), [account, repo, number]);
  return useMemo(
    () => ({ scope, tools, read, error, reload, subject, write, latest }),
    [scope, tools, read, error, reload, subject, write, latest],
  );
}
