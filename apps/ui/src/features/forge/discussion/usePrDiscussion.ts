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
import type { PrAct, Press, ReadStamp } from "../reads";
import { usePrApi } from "../route/usePrRoute";
import type { ForgeApi } from "../store";
import { wasRefused } from "../writeOnce";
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
  /**
   * Sends one change once. A refusal or a lost answer is thrown, and for an edit
   * of a text somebody else changed, {@link EditedMeanwhile} with that text.
   */
  write: (write: ForgePrWrite) => Promise<ForgePrWritten>;
  /** The tools are on their way (again). */
  reading: boolean;
  /** Whether such a change may be sent now, for drawing its control. */
  can: (write: WriteKind) => boolean;
};

/** A change to the discussion, as far as the rule for it goes. */
export type WriteKind = {
  type: ForgePrWrite["type"];
  subject?: ForgePrSubject;
};

/** Which rule (`reads.ts`) a change to the discussion falls under. */
export function actOfWrite({ type, subject }: WriteKind): PrAct {
  switch (type) {
    case "submit_review":
      return "review";
    case "edit_comment":
    case "resolve_thread":
      return "discuss";
    case "react":
      return subject?.type === "pull_request" ? "edit" : "discuss";
    case "edit":
    case "set_labels":
    case "set_reviewers":
      return "edit";
  }
}

/** An edit was refused, because the forge has other words by now: `theirs`. */
export class EditedMeanwhile extends Error {
  constructor(
    readonly theirs: string,
    cause: unknown,
  ) {
    super(errorText(cause), { cause });
  }
}

const NO_STAMP = () => null;

const keyOf = (subject: ForgePrSubject) =>
  subject.type === "pull_request" ? subject.type : `${subject.type}:${subject.comment_id}`;

export function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** The forge has something else by now than the page showed. */
export function isConflict(cause: unknown): boolean {
  return cause instanceof ReinRequestError && cause.proto.code === "conflict";
}

/** What the forge has now for the text `change` edits, or null when it cannot be read. */
async function textNow(
  api: ForgeApi,
  repo: ForgeRepoRef,
  number: number,
  accountId: string | null,
  change: ForgePrWrite,
  readFailed: (cause: unknown) => void,
): Promise<string | null> {
  try {
    if (change.type === "edit") {
      const pr = await api.getPr(repo, number, accountId);
      return change.title ? pr.summary.title : pr.body;
    }
    if (change.type !== "edit_comment") return null;
    const { subject } = change;
    if (subject.type === "pull_request") return null;
    const page = await api.comments(repo, number, accountId);
    const comments =
      subject.type === "comment"
        ? page.comments
        : page.threads.flatMap((thread) => thread.comments);
    return comments.find((item) => item.comment_id === subject.comment_id)?.body ?? null;
  } catch (cause) {
    readFailed(cause);
    return null;
  }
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
  press,
  can,
  onWritten,
  onReadFailed,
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
  /** Asked when a change is sent: what it goes through, or null while it may not be done. */
  press: (act: PrAct) => Pick<Press, "api"> | null;
  /** The same question for drawing a control. */
  can: (act: PrAct) => boolean;
  /** A change was made, or may have been; the page should read what it changed. */
  onWritten: (type: ForgePrWrite["type"]) => void;
  /** Why the text that a refused edit was held against could not be read. */
  onReadFailed: (cause: unknown) => void;
}): PrDiscussion {
  const api = usePrApi();
  const [tools, setTools] = useState<ForgePrReviewTools | null>(null);
  const [read, setRead] = useState<ReadStamp | null>(null);
  const page = useLatest({ stamp, press });
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);
  const asked = JSON.stringify([signal, nonce]);
  /** The question the last answer, or failure, was for. */
  const [answered, setAnswered] = useState<string | null>(null);

  useEffect(() => {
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
        setAnswered(asked);
        setTools(next);
        // They are about the commit they name, so a push takes the review back.
        setRead(from && { ...from, head: next.head_sha });
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setAnswered(asked);
        // Controls from an older read could change something that moved on.
        setTools(null);
        setError(hasNoActions(cause) ? null : errorText(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, asked]);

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
      const go = page.current.press(actOfWrite(change));
      if (!go) throw new Error(i18n.t("pullRequests:notReadYet"));
      try {
        const written = await go.api.writePr(repo, number, accountId, change);
        onWritten(change.type);
        return written;
      } catch (cause) {
        // It may have been made: the page shows what the forge has now before
        // anybody decides whether to send it again.
        if (!wasRefused(cause)) onWritten(change.type);
        // Asked of the same computer and account that refused it.
        const theirs = isConflict(cause)
          ? await textNow(go.api, repo, number, accountId, change, onReadFailed)
          : null;
        throw theirs === null ? cause : new EditedMeanwhile(theirs, cause);
      } finally {
        // After a refusal too: something changed, or is not allowed any more.
        reload();
      }
    },
    [repo, number, accountId, onWritten, onReadFailed, reload],
  );
  const scope = useMemo(() => prScope(account, repo, number), [account, repo, number]);
  return {
    scope,
    tools,
    read,
    error,
    reading: accountId !== null && answered !== asked,
    reload,
    subject,
    write,
    can: (kind) => can(actOfWrite(kind)),
  };
}
