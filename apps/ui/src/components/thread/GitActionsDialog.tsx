import "@/styles/viewParts.css";
import "@/styles/projectDialogs.css";

import {
  ArrowDownIcon,
  ArrowUpIcon,
  CheckIcon,
  GitBranchIcon,
  GitCommitHorizontalIcon,
  GitPullRequestIcon,
  PenLineIcon,
  RefreshCwIcon,
} from "lucide-react";
import {
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel, TextRoom } from "@/components/common/SwapLabel";
import { Button, buttonVariants } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { ActButton } from "@/features/forge/SwapLabel";
import { ForgeApi, forgeLabel } from "@/features/forge/store";
import {
  atPin,
  chainTarget,
  describeError,
  generationTarget,
  isConflict,
  NO_MESSAGE,
  pinAfterCommit,
  unconfirmedPush,
  unconfirmedWrite,
} from "@/features/git-actions/chain";
import {
  type CommitSelection,
  changesKey,
  commitSelection,
  type ForgeContext,
  lacksDestination,
  lostExclusions,
  MOVES,
  type Moved,
  movedFrom,
  movedSince,
  placeKey,
  pullRequestBase,
  stillChanged,
} from "@/features/git-actions/logic";
import { NoDestination } from "@/features/git-actions/NoDestination";
import { placeText } from "@/features/git-actions/place";
import {
  clearCommitDraft,
  dropCommitMessage,
  dropStrayExclusions,
  editCommitDraft,
  endGitAction,
  excludedFor,
  gitActionsApi,
  gitThreadKey,
  noteUnreadPush,
  type PullRequestText,
  readAgain,
  requestTo,
  type SentCommitDraft,
  sentCommitDraft,
  setGitStep,
  startCommitMessage,
  startGitAction,
  unreadPush,
  useCommitDraft,
  useGitStep,
  useUnreadPush,
} from "@/features/git-actions/store";
import { loadForgeContext } from "@/features/git-actions/useGitRepoState";
import type {
  ForgeRepoRef,
  GitCommitResult,
  GitPushResult,
  GitTarget,
  GitThreadStatus,
  ThreadSummary,
} from "@/gen";
import { dropEmptyFields, useFormDraft } from "@/hooks/use-form-draft";
import { useLatest } from "@/hooks/use-latest";
import { usePress } from "@/hooks/use-press";
import { useWorkspaceUpdates } from "@/lib/client/useWorkspaceUpdates";
import { formatList } from "@/lib/i18n";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { isImeKey } from "@/lib/softwareKeyboard";
import { pushToast, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

/**
 * The error as shown: the daemon's own text, or the dialog's fallback in the
 * active language (`NO_MESSAGE` stands in for an error with no text).
 */
function shownError(error: string, t: (key: "git.failed") => string): string {
  return error === NO_MESSAGE ? t("git.failed") : error;
}

/** Files named in one sentence. */
const NAMED_FILES = 3;

/** Long enough to read what a half-finished open left behind. */
const PARTIAL_TOAST_MS = 15_000;

/**
 * Whether a dialog is on screen, for an answer that outlives it: an error with
 * no dialog left to show it is said in a toast instead of nowhere.
 */
function useShown(open: boolean): RefObject<boolean> {
  const shown = useRef(open);
  useEffect(() => {
    shown.current = open;
    return () => {
      shown.current = false;
    };
  }, [open]);
  return shown;
}

/**
 * What a question says, or that what it asks about is not as it was. All of it
 * has its room from the start, so nothing under it moves when that is noticed.
 */
function QuestionText({ moved, children }: { moved: Moved | null; children: ReactNode }) {
  const { t } = useTranslation("dialogs");
  return (
    <span className="q-swap q-swap-label q-swap-lines" role="status">
      <span className="q-swap-i" data-on>
        {moved ? t(`git.moved.${moved}`) : children}
      </span>
      {MOVES.map((move) => (
        <TextRoom key={move} text={t(`git.moved.${move}`)} />
      ))}
    </span>
  );
}

/**
 * One group of changes: its exact count and the paths the daemon sent. With
 * `choice`, each path has a checkbox; a path in two groups is one choice.
 */
function ChangeSet({
  label,
  count,
  paths,
  truncated,
  choice,
}: {
  label: string;
  count: number;
  paths: string[];
  truncated: boolean;
  choice: {
    /** The next commit can take this group at all. */
    offered: boolean;
    excluded: ReadonlySet<string>;
    partly: ReadonlySet<string>;
    disabled: boolean;
    toggle: (path: string) => void;
  } | null;
}) {
  const { t } = useTranslation("dialogs");
  return (
    <div className="q-git-changes-row">
      <span className="t">
        {label}
        <span className="q-faint"> {count}</span>
      </span>
      {paths.length === 0 ? null : (
        <ul className="q-git-paths" aria-label={t("git.paths", { label })}>
          {paths.map((path) =>
            choice ? (
              <li key={path}>
                <label className={cn("q-git-path", !choice.offered && "off")}>
                  <input
                    type="checkbox"
                    className="sr-only"
                    checked={choice.offered && !choice.excluded.has(path)}
                    disabled={!choice.offered || choice.disabled}
                    onChange={() => choice.toggle(path)}
                  />
                  <span
                    className={cn("q-check", choice.offered && !choice.excluded.has(path) && "on")}
                    aria-hidden
                  >
                    {choice.offered && !choice.excluded.has(path) ? (
                      <CheckIcon className="q-icon s14" strokeWidth={2} />
                    ) : null}
                  </span>
                  <span className="q-mono">{path}</span>
                  {choice.partly.has(path) ? (
                    <span className="q-git-partly">{t("git.partlyStaged")}</span>
                  ) : null}
                </label>
              </li>
            ) : (
              <li key={path} className="q-mono">
                {path}
              </li>
            ),
          )}
          {truncated ? (
            <li className="q-faint">{t("git.more", { count: count - paths.length })}</li>
          ) : null}
        </ul>
      )}
    </div>
  );
}

/**
 * A quiet panel for the thread's branch: what changed, a commit message with
 * Generate, and push. Nothing here invents state: every count and path comes
 * from git on the host, and every failure shows git's or the forge's message.
 *
 * What it sends is pinned to the status it shows. A newer one replaces that by
 * itself only while the branch, its latest commit and its remote are the same;
 * otherwise the panel says so and does nothing until the person looks again.
 */
export function GitActionsDialog({
  summary,
  open,
  before = null,
  onOpenChange,
  chain,
}: {
  summary: ThreadSummary;
  open: boolean;
  /** What the person had seen, when they came here to look again. */
  before?: GitThreadStatus | null;
  onOpenChange: (open: boolean) => void;
  /**
   * A one-click chain that stopped for a message, or whose commit failed:
   * the panel says why, and its primary button carries on with the message
   * and files chosen here.
   */
  chain?: {
    label: string;
    /** What the chain was decided from. */
    status?: GitThreadStatus;
    /** The person looked again: this is what they see now. */
    onSeen?: (status: GitThreadStatus) => void;
    notice?: string;
    /** Why the commit failed the last time. */
    error?: string;
    /** `paths` is `null` for a commit of everything. */
    run: (
      message: string,
      includeUnstaged: boolean,
      paths: string[] | null,
      whole: string[],
    ) => void;
    /** Opens Settings → Source control, where generation is switched on. */
    openSettings?: () => void;
  };
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  const [status, setStatus] = useState<GitThreadStatus | null>(null);
  /** The newer status that is not the branch, commit or remote shown here. */
  const [newer, setNewer] = useState<{ status: GitThreadStatus; moved: Moved } | null>(null);
  /**
   * What was shown before the person looked again. An amended commit or another
   * push address leaves every count as it was, so both stand beside each other
   * until the next press.
   */
  const [was, setWas] = useState<GitThreadStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<null | "commit" | "push" | "both">(null);
  const [generating, setGenerating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Generate answered that generation is off in Settings. */
  const [generationOff, setGenerationOff] = useState(false);
  const [prOpen, setPrOpen] = useState(false);
  /** Counts Generates; one left behind by closing the panel no longer reports here. */
  const generation = useRef(0);

  const machine = useApp((state) => state.focus);
  const api = useMemo(() => gitActionsApi(machine), [machine]);
  const threadId = summary.thread_id;
  const thread = gitThreadKey(summary);
  // One git action per thread: also one started before this panel was here.
  const running = useGitStep(thread) !== undefined;
  const shown = useShown(open);
  // What was typed and chosen survives closing the panel; a commit clears it.
  const draft = useCommitDraft(thread);
  const { message } = draft;
  // The chain stages everything, so the panel continuing it starts that way.
  const includeUnstaged = draft.includeUnstaged ?? chain !== undefined;
  const workspace = summary.workspace_path;
  /** What was taken out on this branch; what was on another one is not left out here. */
  const excluded = excludedFor(draft, workspace, status?.branch ?? null);
  const selection: CommitSelection | null = status
    ? commitSelection(status, includeUnstaged, excluded)
    : null;
  const paths = selection?.paths ?? null;
  const whole = selection?.whole ?? [];
  /**
   * Files left out that this status gives no way to keep out. `paths` says
   * "everything" then, and before any status, so nothing goes by it.
   */
  const lost = status ? lostExclusions(status, includeUnstaged, excluded) : draft.excluded;
  /** Files left out on another branch, which are in the commit again on this one. */
  const [tickedAgain, setTickedAgain] = useState<readonly string[]>([]);
  /** Drops what was left out elsewhere, and keeps it to say so. */
  const settleExclusions = useCallback(
    (next: GitThreadStatus) => {
      const again = stillChanged(next, dropStrayExclusions(thread, workspace, next.branch));
      if (again.length > 0) setTickedAgain(again);
    },
    [thread, workspace],
  );

  const latest = useLatest({ status, chain });
  /** Numbers the reads and writes: only the last one's status is taken. */
  const statusSeq = useRef(0);
  const pushes = useUnreadPush(thread);
  /** The unread pushes there were when the status shown was asked for. */
  const [readAfter, setReadAfter] = useState(() => unreadPush(thread));
  /** A push landed and the status after it is not in: this is from before it. */
  const unread = status !== null && pushes > readAfter;

  /** Takes what the person is about to see; `again` when they had seen another one. */
  const show = useCallback(
    (next: GitThreadStatus, again = false) => {
      const { status: seen } = latest.current;
      if (again && seen && movedSince(seen, next)) setWas((first) => first ?? seen);
      settleExclusions(next);
      setStatus(next);
      setNewer(null);
      latest.current.chain?.onSeen?.(next);
    },
    [settleExclusions],
  );
  /** Holds a status nobody asked for against what the person is deciding from. */
  const offer = useCallback(
    (next: GitThreadStatus, seen: GitThreadStatus | null) => {
      const moved = seen && movedSince(seen, next);
      if (!moved) settleExclusions(next);
      setStatus(moved ? seen : next);
      setNewer(moved ? { status: next, moved } : null);
    },
    [settleExclusions],
  );

  /**
   * Reads the status: `asked` by the person, who then sees what it is now, or
   * because something happened. False when it was not read, or dropped for a
   * later one.
   */
  const refresh = useCallback(
    async (asked: boolean, again = false): Promise<boolean> => {
      statusSeq.current += 1;
      const mine = statusSeq.current;
      const after = unreadPush(thread);
      if (asked) setLoading(true);
      try {
        const next = await api.status(threadId);
        if (mine !== statusSeq.current) return false;
        setReadAfter(after);
        if (asked) {
          show(next, again);
          setError(null);
        } else offer(next, latest.current.status);
        return true;
      } catch (cause) {
        if (asked && mine === statusSeq.current) setError(describeError(cause));
        return false;
      } finally {
        if (asked) setLoading(false);
      }
    },
    [api, offer, show, thread, threadId],
  );

  useEffect(() => {
    generation.current += 1;
    setGenerating(false);
    if (!open) {
      statusSeq.current += 1;
      setNewer(null);
      setError(null);
      setGenerationOff(false);
      setBusy(null);
      setLoading(false);
      return;
    }
    // A chain that comes here was decided from a status of its own, which this
    // panel goes on from; otherwise this is the first look.
    const decided = latest.current.chain?.status;
    if (!decided) {
      void refresh(true);
      return;
    }
    setStatus(decided);
    setNewer(null);
    setLoading(true);
    void refresh(false).finally(() => setLoading(false));
  }, [open, refresh]);

  /** Something changed while a write of this thread ran, whose answer may not know it. */
  const due = useRef(false);
  const changed = () => {
    if (running) due.current = true;
    else void refresh(false);
  };
  useWorkspaceUpdates(
    machine,
    workspace,
    open,
    (update) => {
      if (update.kind === "git_status_changed") changed();
    },
    changed,
  );
  const idle = open && !running;
  useEffect(() => {
    if (!idle || !due.current) return;
    due.current = false;
    void refresh(false);
  }, [idle, refresh]);
  useEffect(() => {
    if (!idle || !unread) return;
    return readAgain(() => refresh(false));
  }, [idle, unread, refresh]);

  useEffect(() => {
    if (before) setWas(before);
  }, [before]);
  // The next press is a yes to what is there now.
  useEffect(() => {
    if (!running) return;
    setWas(null);
    setTickedAgain([]);
  }, [running]);
  /** What it was and what it is, while they are not the same place. */
  const compared = newer
    ? { from: status, to: newer.status }
    : was && status && movedSince(was, status)
      ? { from: was, to: status }
      : null;

  const lookAgain = () => {
    setError(null);
    if (newer) show(newer.status, true);
    // What was found then may be old by now, too.
    void refresh(true, true);
  };

  const generate = async () => {
    generation.current += 1;
    const mine = generation.current;
    const current = () => generation.current === mine;
    const write = startCommitMessage(thread);
    setGenerating(true);
    setError(null);
    setGenerationOff(false);
    try {
      const generated = await api.generateCommitMessage(
        threadId,
        includeUnstaged,
        paths,
        generationTarget(status, false),
        whole,
      );
      if (generated) write(generated);
      // Off never touches what the person typed; it only says why nothing
      // was written.
      else if (current()) setGenerationOff(true);
    } catch (cause) {
      if (current()) setError(describeError(cause));
    } finally {
      if (current()) setGenerating(false);
    }
  };

  const failed = (step: "commit" | "push", cause: unknown) => {
    const uncertain = step === "push" ? unconfirmedPush(cause) : unconfirmedWrite(cause);
    const reason = uncertain
      ? `${shownError(describeError(cause), t)} ${t(step === "push" ? "git.pushUnconfirmed" : "git.commitUnconfirmed")}`
      : describeError(cause);
    if (shown.current) {
      setError(reason);
      // Refused, or nobody knows: find out what is different, and say so beside
      // the reason. Never taken for what was on screen.
      if (unconfirmedPush(cause) || isConflict(cause)) void refresh(false);
    } else {
      pushToast({
        title: uncertain ? t("git.unconfirmed") : t(`gitButton.failed.${step}`),
        description: shownError(reason, t),
        variant: "error",
      });
    }
  };

  /**
   * What a write goes out for: the branch, commit and remote on screen. Null
   * while something newer waits to be looked at, or nothing was read yet.
   */
  const seen = newer || unread || !status || status.index_lock ? null : status;

  const committed = (result: GitCommitResult, at: GitThreadStatus, sent: SentCommitDraft) => {
    statusSeq.current += 1;
    // A hook may have added a commit of its own, which nobody has seen.
    offer(result.status, at);
    clearCommitDraft(thread, sent);
    pushToast({
      title: t("git.committed", { commit: result.short_commit, subject: result.subject }),
      variant: "success",
    });
  };

  const pushed = (result: GitPushResult, at: GitThreadStatus) => {
    statusSeq.current += 1;
    // What is shown stays, as what was last known, until it can be read.
    if (result.status_unavailable) noteUnreadPush(thread);
    else offer(result.status, at);
    pushToast({
      title: t("git.pushed", { branch: result.branch, upstream: result.upstream }),
      ...(result.status_unavailable ? { description: t("git.pushedUnread") } : {}),
      variant: "success",
    });
  };

  const commit = async () => {
    const pin = seen && chainTarget(seen, "commit");
    if (lost.length > 0 || !seen || !pin || !startGitAction(thread, "committing")) return;
    dropCommitMessage(thread);
    const sent = sentCommitDraft(thread);
    setBusy("commit");
    setError(null);
    statusSeq.current += 1;
    try {
      const result = await api.commit(threadId, message, includeUnstaged, paths, pin, whole);
      committed(result, atPin(seen, pinAfterCommit(pin, result)), sent);
    } catch (cause) {
      failed("commit", cause);
    } finally {
      endGitAction(thread);
      setBusy(null);
    }
  };

  const push = async () => {
    const pin = seen && chainTarget(seen, "push");
    if (!seen || !pin || !startGitAction(thread, "pushing")) return;
    setBusy("push");
    setError(null);
    statusSeq.current += 1;
    try {
      pushed(await api.push(threadId, true, pin), seen);
    } catch (cause) {
      failed("push", cause);
    } finally {
      endGitAction(thread);
      setBusy(null);
    }
  };

  const commitAndPush = async () => {
    // One busy state for the whole pair: the button that started it says so
    // until both the commit and the push are done.
    let pin = seen && chainTarget(seen, "commit_push");
    if (lost.length > 0 || !seen || !pin || !startGitAction(thread, "committing")) return;
    dropCommitMessage(thread);
    const sent = sentCommitDraft(thread);
    setBusy("both");
    setError(null);
    statusSeq.current += 1;
    let step: "commit" | "push" = "commit";
    try {
      const result = await api.commit(threadId, message, includeUnstaged, paths, pin, whole);
      pin = pinAfterCommit(pin, result);
      committed(result, atPin(seen, pin), sent);
      step = "push";
      setGitStep(thread, "pushing");
      pushed(await api.push(threadId, true, pin), atPin(seen, pin));
    } catch (cause) {
      failed(step, cause);
    } finally {
      endGitAction(thread);
      setBusy(null);
    }
  };

  // Once the daemon has answered, its status wins: a detached HEAD it reports
  // is a real state, not a reason to fall back to the thread's old branch.
  const detached = status !== null && status.branch === null;
  const branch = status ? status.branch : (summary.branch ?? null);
  /** The daemon could not decide where a push goes, so none is offered. */
  const nowhere = status !== null && !detached && lacksDestination(status);
  const canPush = !running && !loading && seen !== null && !detached && !nowhere;
  const unchosen = selection?.unchosen ?? null;
  const canCommit =
    message.trim().length > 0 &&
    !running &&
    !loading &&
    seen !== null &&
    !detached &&
    !selection?.none &&
    lost.length === 0 &&
    unchosen === null;
  const press = usePress();
  /** Everything on screen that a commit or a push from here is a yes to. */
  const asked = JSON.stringify([
    placeKey(status),
    newer !== null,
    unread,
    message,
    includeUnstaged,
    paths,
    lost,
    changesKey(status),
  ]);
  const place = status ? placeText(t, status) : null;
  const runChain = () => {
    // It came while the panel was open on something else.
    if (chain?.status && seen && movedSince(chain.status, seen)) {
      offer(seen, chain.status);
      return;
    }
    dropCommitMessage(thread);
    chain?.run(message.trim(), includeUnstaged, paths, whole);
  };

  const choice = (offered: boolean) =>
    status && selection?.selectable
      ? {
          offered,
          excluded: new Set(excluded),
          partly: new Set(
            status.staged.paths.filter((path) => status.unstaged.paths.includes(path)),
          ),
          disabled: busy !== null,
          toggle: (path: string) =>
            editCommitDraft(thread, {
              excluded: excluded.includes(path)
                ? excluded.filter((out) => out !== path)
                : [...excluded, path],
              // In a rebase no branch is checked out: it stays with the one before.
              excludedOn:
                status.branch === null
                  ? (draft.excludedOn ?? { workspace, branch: "" })
                  : { workspace, branch: status.branch },
            }),
        }
      : null;
  // Files cannot be chosen from a list that leaves some out; an older daemon
  // that cannot take a choice says nothing of it.
  const tooMany =
    status !== null && status.staged_renames !== undefined && selection?.selectable === false;

  /** A few of the files, and how many more. */
  const named = (files: readonly string[]) => {
    const list = formatList(files.slice(0, NAMED_FILES));
    const more = files.length - NAMED_FILES;
    return more > 0 ? `${list} (${t("git.more", { count: more })})` : list;
  };
  const tickedHere = tickedAgain.filter((path) => !excluded.includes(path));
  /** The staged files are all listed, so what was left out can be kept out of those. */
  const stagedAlone =
    status !== null &&
    includeUnstaged &&
    status.staged.count > 0 &&
    lostExclusions(status, false, excluded).length === 0;

  return (
    <>
      <Dialog open={open} onOpenChange={onOpenChange}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2 font-mono">
              <GitBranchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {branch ?? t("git.noBranch")}
            </DialogTitle>
            <DialogDescription>
              {detached
                ? t("git.detached")
                : status?.upstream
                  ? t("git.tracking", { upstream: status.upstream })
                  : t("git.noUpstream")}
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            {/* One box in every state, as tall before the answer as after it, so the
                message and the buttons under it never move. The files scroll in it. */}
            <div className="q-git-status">
              <div className="q-git-meta">
                {status?.operation ? (
                  <span className="q-badge">
                    {t("git.operation", { operation: status.operation.replace("_", "-") })}
                  </span>
                ) : null}
                {status?.upstream ? (
                  <>
                    <span className="q-mono">
                      <ArrowUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      {t("git.ahead", { count: status.ahead })}
                    </span>
                    <span className="q-mono">
                      <ArrowDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      {t("git.behind", { count: status.behind })}
                    </span>
                  </>
                ) : null}
                <span className="grow" />
                <Tip label={t("common:refresh")}>
                  <button
                    type="button"
                    className="q-ibtn"
                    aria-label={t("git.refresh")}
                    onClick={() => void refresh(true, true)}
                    disabled={loading}
                  >
                    <RefreshCwIcon
                      className={cn("q-icon s14", loading && "q-spin")}
                      strokeWidth={1.5}
                      aria-hidden
                    />
                  </button>
                </Tip>
              </div>
              {status ? (
                <div className="q-git-changes">
                  <ChangeSet
                    label={t("git.staged")}
                    count={status.staged.count}
                    paths={status.staged.paths}
                    truncated={status.staged.truncated}
                    choice={choice(true)}
                  />
                  <ChangeSet
                    label={t("git.unstaged")}
                    count={status.unstaged.count}
                    paths={status.unstaged.paths}
                    truncated={status.unstaged.truncated}
                    choice={choice(includeUnstaged)}
                  />
                  <ChangeSet
                    label={t("git.untracked")}
                    count={status.untracked.count}
                    paths={status.untracked.paths}
                    truncated={status.untracked.truncated}
                    choice={choice(includeUnstaged)}
                  />
                </div>
              ) : loading ? (
                <LoadingState label={t("git.reading")} bodyClassName="q-git-changes">
                  {["38%", "54%", "30%"].map((width) => (
                    <div key={width} className="q-git-changes-row">
                      <Skeleton width={72} height={10} style={{ marginBlock: 3 }} />
                      <Skeleton width={width} height={9} />
                    </div>
                  ))}
                </LoadingState>
              ) : null}
              <div className="q-git-notes">
                {status?.index_lock ? (
                  <p className="q-git-note" role="status">
                    {t("git.indexLocked", { path: status.index_lock })}
                  </p>
                ) : null}
                {status && lost.length > 0 ? (
                  <p className="q-git-note" role="status">
                    {t(selection?.selectable ? "git.leftOutUnnamed" : "git.leftOut", {
                      paths: named(lost),
                    })}{" "}
                    {stagedAlone ? (
                      <>
                        <button
                          type="button"
                          className="q-link"
                          onClick={() => editCommitDraft(thread, { includeUnstaged: false })}
                        >
                          {t("git.onlyStaged")}
                        </button>{" "}
                      </>
                    ) : null}
                    <button
                      type="button"
                      className="q-link"
                      onClick={() => editCommitDraft(thread, { excluded: [], excludedOn: null })}
                    >
                      {t(selection?.selectable ? "git.leaveNothingOut" : "git.takeEverything")}
                    </button>
                  </p>
                ) : null}
                {newer ? (
                  <p className="q-git-note" role="status">
                    {t(`git.moved.${newer.moved}`)}{" "}
                    <button type="button" className="q-link" onClick={lookAgain}>
                      {t("git.lookAgain")}
                    </button>
                  </p>
                ) : unread ? (
                  <p className="q-git-note" role="status">
                    {t("git.unread")}
                  </p>
                ) : null}
                {compared ? (
                  <p className="q-git-note q-git-place" role="status">
                    <span>
                      {t("git.before", {
                        place: (compared.from && placeText(t, compared.from)) ?? "",
                      })}
                    </span>
                    <span>{t("git.now", { place: placeText(t, compared.to) ?? "" })}</span>
                  </p>
                ) : place ? (
                  <p className="q-git-note q-git-place">{place}</p>
                ) : null}
                {nowhere && status ? (
                  <p className="q-git-note" role="status">
                    <NoDestination status={status} />
                  </p>
                ) : null}
                {tickedHere.length > 0 ? (
                  <p className="q-git-note" role="status">
                    {t("git.tickedAgain", { paths: named(tickedHere) })}
                  </p>
                ) : null}
                {tooMany ? <p className="q-git-note">{t("git.tooManyToChoose")}</p> : null}
                {selection?.none ? <p className="q-git-note">{t("git.noneChosen")}</p> : null}
                {unchosen !== null ? (
                  <p className="q-git-note" role="status">
                    {t("git.unchosen", { path: unchosen })}
                  </p>
                ) : null}
                {selection && selection.whole.length > 0 ? (
                  <p className="q-git-note">
                    {t("git.takesWhole", { count: selection.whole.length })}
                  </p>
                ) : null}
              </div>
            </div>

            <div className="q-field q-field-block">
              <div className="t q-git-label">
                <label htmlFor="git-commit-message">{t("git.commitMessage")}</label>
                <button
                  type="button"
                  className="q-btn ghost"
                  {...press.button(asked, { onClick: () => void generate() })}
                  // It would describe what is checked out by now, and send that to a model.
                  disabled={
                    generating ||
                    loading ||
                    status === null ||
                    detached ||
                    busy !== null ||
                    newer !== null ||
                    unchosen !== null ||
                    lost.length > 0
                  }
                >
                  <PenLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  <SwapLabel labels={[t("git.generate"), t("git.generating")]} on={generating} />
                </button>
              </div>
              <textarea
                id="git-commit-message"
                className="q-input q-mono"
                rows={4}
                value={message}
                placeholder={t("git.messagePlaceholder")}
                aria-label={t("git.commitMessage")}
                onChange={(event) => editCommitDraft(thread, { message: event.target.value })}
                onKeyDown={(event) => {
                  if (
                    event.key === "Enter" &&
                    !isImeKey(event) &&
                    (event.metaKey || event.ctrlKey)
                  ) {
                    event.preventDefault();
                    // A held key is one press.
                    if (!canCommit || event.repeat) return;
                    if (chain) runChain();
                    else void commit();
                  }
                }}
              />
            </div>

            <label className="q-addp-check">
              <input
                type="checkbox"
                className="sr-only"
                checked={includeUnstaged}
                onChange={(event) =>
                  editCommitDraft(thread, { includeUnstaged: event.target.checked })
                }
              />
              <span className={cn("q-check", includeUnstaged && "on")} aria-hidden>
                {includeUnstaged ? <CheckIcon className="q-icon s14" strokeWidth={2} /> : null}
              </span>
              {t("git.includeUnstaged")}
            </label>

            {generationOff ? (
              <p className="q-faint" role="status">
                {t("git.generationOff")}
              </p>
            ) : null}
            {chain?.notice ? (
              <div className="q-git-notice" role="status">
                <p className="q-faint q-git-notice-text">{chain.notice}</p>
                {chain.openSettings ? (
                  <button
                    type="button"
                    className="q-btn ghost q-git-notice-go"
                    onClick={chain.openSettings}
                  >
                    {t("gitButton.openSettings")}
                  </button>
                ) : null}
              </div>
            ) : null}
            {(error ?? chain?.error) ? (
              <div className="q-banner err wrap" role="alert">
                {shownError(error ?? chain?.error ?? NO_MESSAGE, t)}
              </div>
            ) : null}
          </DialogBody>
          <DialogFooter className="flex-wrap">
            <Button variant="secondary" onClick={() => setPrOpen(true)} disabled={!canPush}>
              <GitPullRequestIcon className="q-icon s14" aria-hidden />
              {t("git.createPr")}
            </Button>
            <span className="grow" />
            <Button
              variant="secondary"
              {...press.button(asked, { onClick: () => void push() })}
              disabled={!canPush}
            >
              <SwapLabel labels={[t("git.push"), t("git.pushing")]} on={busy === "push"} />
            </Button>
            {chain ? (
              <Button {...press.button(asked, { onClick: runChain })} disabled={!canCommit}>
                <GitCommitHorizontalIcon className="q-icon s14" aria-hidden />
                {chain.label}
              </Button>
            ) : (
              <>
                <Button
                  variant="secondary"
                  {...press.button(asked, { onClick: () => void commitAndPush() })}
                  disabled={!canCommit || nowhere}
                >
                  <SwapLabel
                    labels={[t("git.commitAndPush"), t("git.committingAndPushing")]}
                    on={busy === "both"}
                  />
                </Button>
                <Button
                  {...press.button(asked, { onClick: () => void commit() })}
                  disabled={!canCommit}
                >
                  <GitCommitHorizontalIcon className="q-icon s14" aria-hidden />
                  <SwapLabel
                    labels={[t("git.commit"), t("git.committing")]}
                    on={busy === "commit"}
                  />
                </Button>
              </>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <CreatePullRequestDialog
        summary={summary}
        status={status}
        moved={newer?.moved ?? null}
        onLookAgain={() => {
          setPrOpen(false);
          lookAgain();
        }}
        open={prOpen}
        onOpenChange={setPrOpen}
        // Also after an answer that got lost: what is there now may be another
        // checkout, and the text in that dialog was written for this one.
        onPushed={() => void refresh(false)}
      />
    </>
  );
}

/**
 * The pull request dialog: title, body, base and draft. Generate fills the two
 * text fields and never opens the request; only the person's click does.
 */
export function CreatePullRequestDialog({
  summary,
  status,
  forge: forgeAnswer,
  moved: movedMeanwhile = null,
  onLookAgain,
  open,
  onOpenChange,
  onPushed,
}: {
  summary: ThreadSummary;
  status: GitThreadStatus | null;
  /**
   * The forge's answer a chain decided with (a fork's confirmed main
   * project). Without it, a status that nominates candidates asks the forge
   * itself when the dialog opens.
   */
  forge?: ForgeContext;
  /** What is not as `status` says any more: then nothing opens from it. */
  moved?: Moved | null;
  /** Leaves for the workspace as it is now; what is written here is kept. */
  onLookAgain?: () => void;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onPushed?: () => void;
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  const machine = useApp((state) => state.focus);
  const api = useMemo(() => gitActionsApi(machine), [machine]);
  const forgeApi = useMemo(() => () => new ForgeApi(requestTo(machine)), [machine]);
  const thread = gitThreadKey(summary);
  const running = useGitStep(thread) !== undefined;
  const shown = useShown(open);
  // Only a fresh open seeds the fields. A title that changes, or a status that
  // arrives, must not rewrite text the person is editing.
  // With a push target (every daemon that sends one), the request opens on
  // the repository the branch is pushed to, against that remote's default
  // branch, or, from a fork, on the main project against its default branch
  // (`pr_base`). The open is pinned to that branch, remote and repository:
  // the same record the git button decides from. A daemon without it falls
  // back to the first detected forge remote, as before.
  const target = status?.push_target ?? null;
  const [asked, setAsked] = useState<ForgeContext | null>(null);
  const hasCandidates = (target?.pr_candidates ?? []).length > 0;
  useEffect(() => {
    if (!open || forgeAnswer || !target || !hasCandidates) {
      setAsked(null);
      return;
    }
    let cancelled = false;
    setAsked({ kind: "loading" });
    void loadForgeContext(forgeApi(), target).then((context) => {
      if (!cancelled) setAsked(context);
    });
    return () => {
      cancelled = true;
    };
  }, [open, forgeAnswer, target, hasCandidates, forgeApi]);
  const context: ForgeContext = forgeAnswer ?? asked ?? { kind: "loading" };
  /**
   * The destination is not confirmed: the status nominates a fork's main
   * project and the forge has not answered (still asking, or the lookup
   * failed). Unknown is never safe, so nothing opens until it answers; a
   * failure is shown instead of falling back to the push repository.
   */
  const confirming = hasCandidates && context.kind !== "ready";
  // Why the destination stays unknown, in words; the skeleton is only for
  // a lookup still running.
  const confirmError = !confirming
    ? null
    : context.kind === "error"
      ? context.message
      : context.kind === "no_account"
        ? t("gitButton.reason.noAccount", { forge: forgeLabel(context.repo.forge) })
        : context.kind === "none"
          ? t("pullRequest.noRemote")
          : null;
  const prBase = target ? pullRequestBase(target, context) : null;
  const defaultBase = prBase ? (prBase.branch ?? "") : (status?.default_branch ?? "");
  const opening = useRef({ title: summary.title, base: defaultBase });
  opening.current = { title: summary.title, base: defaultBase };
  // What is typed or generated is kept until the request is open: closing the
  // dialog, another thread or a failure loses none of it. A field nobody
  // touched shows what the dialog opened with.
  const place = ["pull-request", summary.host, summary.thread_id];
  const written = useFormDraft(place);
  const [seed, setSeed] = useState(opening.current);
  const title = written.typed.title ?? seed.title;
  const body = written.typed.body ?? "";
  const base = written.typed.base ?? seed.base;
  const [draft, setDraft] = useState(false);
  const [repo, setRepo] = useState<ForgeRepoRef | null>(null);
  const [repoError, setRepoError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [generationOff, setGenerationOff] = useState(false);
  /** The daemon refused to open it, and this is what had changed. */
  const [refused, setRefused] = useState<Moved | null>(null);
  const moved = movedMeanwhile ?? refused;
  /** No supported forge remote was found for the workspace. */
  const [noRemote, setNoRemote] = useState(false);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a fresh open is the trigger.
  useEffect(() => {
    if (!open) return;
    setSeed(opening.current);
    dropEmptyFields(place, ["title", "base"]);
    setDraft(false);
    setError(null);
    setGenerationOff(false);
    setRepo(null);
    setRepoError(null);
    setNoRemote(false);
    setRefused(null);
  }, [open]);

  // The forge's answer can land after the dialog opened: the base it names
  // replaces the seeded one, never one that was typed.
  useEffect(() => {
    if (open && !confirming) {
      setSeed((current) => ({ ...current, base: opening.current.base }));
    }
  }, [open, confirming]);
  const targetRepo = confirming ? null : (prBase?.repo ?? null);
  const hasTarget = target !== null;
  /** The daemon could not decide where the branch is pushed: no remote is taken for it. */
  const nowhere = status !== null && lacksDestination(status);
  useEffect(() => {
    if (!open) return;
    if (nowhere) {
      setRepo(null);
      setNoRemote(true);
      return;
    }
    if (confirming) {
      setRepo(null);
      setRepoError(confirmError);
      return;
    }
    if (hasTarget) {
      setRepo(targetRepo);
      setNoRemote(targetRepo === null);
      return;
    }
    let cancelled = false;
    void (async () => {
      try {
        const remotes = await forgeApi().detectRepo(summary.workspace_path);
        if (cancelled) return;
        const first = remotes[0]?.repo ?? null;
        setRepo(first);
        if (!first) {
          setNoRemote(true);
        }
      } catch (cause) {
        if (!cancelled) setRepoError(describeError(cause));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [
    open,
    summary.workspace_path,
    hasTarget,
    targetRepo,
    confirming,
    confirmError,
    forgeApi,
    nowhere,
  ]);

  const generate = async () => {
    const before = written.read();
    setGenerating(true);
    setError(null);
    setGenerationOff(false);
    try {
      const text: PullRequestText = await api.generatePullRequest(
        summary.thread_id,
        base.trim() || null,
        false,
        prBase?.remote ?? null,
        generationTarget(status, true),
      );
      if (!text.title && !text.body) {
        setGenerationOff(true);
      } else {
        // A field written in while the model worked keeps what was written.
        const now = written.read();
        written.type({
          ...(text.title && now.title === before.title ? { title: text.title } : {}),
          ...(now.body === before.body ? { body: text.body } : {}),
        });
      }
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setGenerating(false);
    }
  };

  const press = usePress();
  const goesTo = status ? placeText(t, status) : null;
  const create = async () => {
    if (!repo || moved || nowhere || status?.index_lock || !startGitAction(thread, "opening_pr"))
      return;
    const sent = written.read();
    const pin: GitTarget | null = target
      ? {
          ...(status?.head_commit === undefined ? {} : { head_commit: status.head_commit }),
          branch: target.branch,
          push_remote: target.remote,
          push_url: target.url,
          // Pinned like the button's own open: a changed upstream refuses
          // it rather than opening on another repository.
          ...(prBase?.repo ? { base_repo: prBase.repo } : {}),
        }
      : null;
    setBusy(true);
    setError(null);
    try {
      const pr = await forgeApi().openPr(
        summary.thread_id,
        repo,
        title.trim(),
        body,
        base.trim(),
        draft,
        pin,
      );
      const ref = `${pr.summary.repo.owner}/${pr.summary.repo.repo}#${pr.summary.number}`;
      if (draft && !pr.summary.draft) {
        // The request exists, only not as a draft. The dialog still closes,
        // so nobody opens it a second time from here.
        const forge = forgeLabel(pr.summary.repo.forge);
        pushToast({
          title: t("pullRequest.openedNotDraft", { ref }),
          description: t("pullRequest.notDraftHint", { forge }),
          variant: "info",
          ttlMs: PARTIAL_TOAST_MS,
          action: {
            label: t("gitButton.viewPr"),
            onClick: () => void openExternalUrl(pr.summary.web_url),
          },
        });
      } else {
        pushToast({ title: t("pullRequest.opened", { ref }), variant: "success" });
      }
      written.clear(sent);
      onPushed?.();
      onOpenChange(false);
    } catch (cause) {
      const uncertain = unconfirmedPush(cause);
      if (uncertain) onPushed?.();
      const reason = uncertain
        ? `${shownError(describeError(cause), t)} ${t("git.pushUnconfirmed")}`
        : describeError(cause);
      if (shown.current) {
        setError(reason);
        if (pin && isConflict(cause)) {
          const now = await api.status(summary.thread_id).catch(() => null);
          setRefused(now && movedFrom(pin, now));
        }
      } else {
        pushToast({
          title: uncertain ? t("git.unconfirmed") : t("gitButton.failed.pr"),
          description: shownError(reason, t),
          variant: "error",
        });
      }
    } finally {
      endGitAction(thread);
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("pullRequest.title")}</DialogTitle>
          <DialogDescription>
            <QuestionText moved={moved}>
              {repo
                ? prBase?.headOwner
                  ? t("pullRequest.repoFromFork", {
                      repo: `${repo.owner}/${repo.repo}`,
                      forge: forgeLabel(repo.forge),
                      head: `${prBase.headOwner}:${target?.branch ?? ""}`,
                    })
                  : t("pullRequest.repo", {
                      repo: `${repo.owner}/${repo.repo}`,
                      forge: forgeLabel(repo.forge),
                    })
                : ((repoError && shownError(repoError, t)) ??
                  (noRemote ? (
                    t("pullRequest.noRemote")
                  ) : (
                    <LoadingState inline label={t("pullRequest.looking")} className="block">
                      <Skeleton width={180} height={9} style={{ marginBlock: 4 }} />
                    </LoadingState>
                  )))}
            </QuestionText>
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {status?.index_lock ? (
            <p className="q-git-note" role="status">
              {t("git.indexLocked", { path: status.index_lock })}
            </p>
          ) : goesTo ? (
            <p className="q-git-note q-git-place">{goesTo}</p>
          ) : null}
          {target?.counts_unknown && !moved ? (
            <p className="q-git-note" role="status">
              {t("gitButton.confirm.mayPush", { branch: target.branch })}
            </p>
          ) : null}
          {nowhere && status ? (
            <p className="q-git-note" role="status">
              <NoDestination status={status} />
            </p>
          ) : null}
          <div className="q-field q-field-block">
            <div className="t q-git-label">
              <label htmlFor="git-pr-title">{t("pullRequest.titleField")}</label>
              <button
                type="button"
                className="q-btn ghost"
                {...press.button(JSON.stringify([placeKey(status), base, prBase?.remote, moved]), {
                  onClick: () => void generate(),
                })}
                // It would describe what is checked out by now, and send that to a model.
                disabled={generating || busy || moved !== null || !status?.branch}
              >
                <PenLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                <SwapLabel labels={[t("git.generate"), t("git.generating")]} on={generating} />
              </button>
            </div>
            <input
              id="git-pr-title"
              className="q-input"
              value={title}
              aria-label={t("pullRequest.titleLabel")}
              onChange={(event) => written.type({ title: event.target.value })}
            />
          </div>

          <label className="q-field q-field-block">
            <span className="t">{t("pullRequest.description")}</span>
            <textarea
              className="q-input"
              rows={5}
              value={body}
              aria-label={t("pullRequest.descriptionLabel")}
              onChange={(event) => written.type({ body: event.target.value })}
            />
          </label>

          <div className="q-git-pr-fields">
            <label className="q-field q-field-block">
              <span className="t">{t("pullRequest.base")}</span>
              <input
                className="q-input q-mono"
                value={base}
                aria-label={t("pullRequest.base")}
                onChange={(event) => written.type({ base: event.target.value })}
              />
              <span className="s">
                {status !== null && !defaultBase
                  ? t("pullRequest.baseNoDefault")
                  : t("pullRequest.baseHint")}
              </span>
            </label>
            <label className="q-addp-check q-git-draft">
              <input
                type="checkbox"
                className="sr-only"
                checked={draft}
                onChange={(event) => setDraft(event.target.checked)}
              />
              <span className={cn("q-check", draft && "on")} aria-hidden>
                {draft ? <CheckIcon className="q-icon s14" strokeWidth={2} /> : null}
              </span>
              {t("pullRequest.draft")}
            </label>
          </div>

          {generationOff ? (
            <p className="q-faint" role="status">
              {t("git.generationOff")}
            </p>
          ) : null}
          {error ? (
            <div className="q-banner err wrap" role="alert">
              {shownError(error, t)}
            </div>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button
            variant="ghost"
            onClick={() => (moved && onLookAgain ? onLookAgain() : onOpenChange(false))}
          >
            <SwapLabel
              labels={[t("common:cancel"), t("git.lookAgain")]}
              on={moved !== null && onLookAgain !== undefined}
            />
          </Button>
          <ActButton
            className={buttonVariants()}
            {...press.button(
              JSON.stringify([
                placeKey(status),
                moved,
                repo,
                title,
                body,
                base,
                draft,
                target?.counts_unknown,
              ]),
              { onClick: () => void create() },
            )}
            disabled={
              running ||
              nowhere ||
              !!status?.index_lock ||
              moved !== null ||
              !repo ||
              !title.trim() ||
              !base.trim()
            }
          >
            <SwapLabel labels={[t("pullRequest.open"), t("pullRequest.opening")]} on={busy} />
          </ActButton>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Confirms pushing straight to a default branch before running the git chain,
 * and, with `newBranch`, offers to move the work to a branch of its own.
 */
export function GitDefaultBranchConfirmDialog({
  open,
  title,
  description,
  cancelLabel,
  continueLabel,
  newBranch,
  moved = null,
  place = null,
  asked = "",
  onLookAgain,
  onCancel,
  onContinue,
}: {
  open: boolean;
  title: string;
  description: string;
  cancelLabel: string;
  continueLabel: string;
  newBranch?: {
    suggested: string;
    /** What was typed over the suggestion; the caller keeps it. */
    typed: string | undefined;
    onType: (name: string) => void;
    fieldLabel: string;
    actionLabel: string;
    note?: string;
    onCreate: (name: string) => void;
  };
  /** What is not as the question says any more: then the answer to it is off. */
  moved?: Moved | null;
  /** The commit it is about and where the push goes, in words. */
  place?: string | null;
  /** The same as a key: a press that began on another one does nothing. */
  asked?: string;
  /** Leaves the question for the workspace as it is now. */
  onLookAgain: () => void;
  onCancel: () => void;
  onContinue: () => void;
}) {
  const { t } = useTranslation("dialogs");
  // The suggestion may arrive after the dialog; a typed name stays.
  const name = newBranch?.typed ?? newBranch?.suggested ?? "";
  const press = usePress();
  const about = JSON.stringify([asked, title, description, moved]);
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onCancel()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>
            <QuestionText moved={moved}>{description}</QuestionText>
          </DialogDescription>
          {place ? <p className="q-git-note q-git-place">{place}</p> : null}
        </DialogHeader>
        {newBranch ? (
          <DialogBody>
            <label className="q-field q-field-block">
              <span className="t">{newBranch.fieldLabel}</span>
              <input
                className="q-input q-mono"
                value={name}
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                onChange={(event) => newBranch.onType(event.target.value)}
              />
              {newBranch.note ? <span className="s">{newBranch.note}</span> : null}
            </label>
          </DialogBody>
        ) : null}
        <DialogFooter className={newBranch ? "flex-wrap" : undefined}>
          {/* Both leave without doing anything, so they share a place. */}
          <Button variant="ghost" onClick={moved ? onLookAgain : onCancel}>
            <SwapLabel labels={[cancelLabel, t("git.lookAgain")]} on={moved !== null} />
          </Button>
          <ActButton
            className={buttonVariants({ variant: newBranch ? "secondary" : "default" })}
            {...press.button(about, { onClick: onContinue })}
            disabled={moved !== null}
          >
            {continueLabel}
          </ActButton>
          {newBranch ? (
            <ActButton
              className={buttonVariants()}
              {...press.button(JSON.stringify([about, name]), {
                onClick: () => newBranch.onCreate(name.trim()),
              })}
              disabled={moved !== null || !name.trim()}
            >
              {newBranch.actionLabel}
            </ActButton>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
