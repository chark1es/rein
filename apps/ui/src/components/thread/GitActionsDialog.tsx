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
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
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
import { ForgeApi, forgeLabel } from "@/features/forge/store";
import { describeError, NO_MESSAGE } from "@/features/git-actions/chain";
import {
  type CommitSelection,
  commitSelection,
  type ForgeContext,
  pullRequestBase,
} from "@/features/git-actions/logic";
import {
  clearCommitDraft,
  dropCommitMessage,
  editCommitDraft,
  gitActionsApi,
  type PullRequestText,
  startCommitMessage,
  useCommitDraft,
} from "@/features/git-actions/store";
import { loadForgeContext } from "@/features/git-actions/useGitRepoState";
import type { ForgeRepoRef, GitThreadStatus, ThreadSummary } from "@/gen";
import { getClient, pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

/**
 * The error as shown: the daemon's own text, or the dialog's fallback in the
 * active language (`NO_MESSAGE` stands in for an error with no text).
 */
function shownError(error: string, t: (key: "git.failed") => string): string {
  return error === NO_MESSAGE ? t("git.failed") : error;
}

const forgeApi = () => new ForgeApi((request, options) => getClient().request(request, options));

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
 */
export function GitActionsDialog({
  summary,
  open,
  onOpenChange,
  chain,
}: {
  summary: ThreadSummary;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /**
   * A one-click chain that stopped for a message, or whose commit failed:
   * the panel says why, and its primary button carries on with the message
   * and files chosen here.
   */
  chain?: {
    label: string;
    notice?: string;
    /** Why the commit failed the last time. */
    error?: string;
    /** `paths` is `null` for a commit of everything. */
    run: (message: string, includeUnstaged: boolean, paths: string[] | null) => void;
    /** Opens Settings → Source control, where generation is switched on. */
    openSettings?: () => void;
  };
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  const [status, setStatus] = useState<GitThreadStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<null | "commit" | "push" | "both">(null);
  const [generating, setGenerating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Generate answered that generation is off in Settings. */
  const [generationOff, setGenerationOff] = useState(false);
  const [prOpen, setPrOpen] = useState(false);
  /** Counts Generates; one left behind by closing the panel no longer reports here. */
  const generation = useRef(0);

  const api = useMemo(gitActionsApi, []);
  const threadId = summary.thread_id;
  // What was typed and chosen survives closing the panel; a commit clears it.
  const draft = useCommitDraft(threadId);
  const { message } = draft;
  // The chain stages everything, so the panel continuing it starts that way.
  const includeUnstaged = draft.includeUnstaged ?? chain !== undefined;
  const selection: CommitSelection | null = status
    ? commitSelection(status, includeUnstaged, draft.excluded)
    : null;
  const paths = selection?.paths ?? null;
  // New files among chosen paths are only added with this on.
  const stageAll = includeUnstaged || paths !== null;

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      setStatus(await api.status(threadId));
      setError(null);
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setLoading(false);
    }
  }, [api, threadId]);

  useEffect(() => {
    generation.current += 1;
    setGenerating(false);
    if (!open) {
      setError(null);
      setGenerationOff(false);
      setBusy(null);
      return;
    }
    void refresh();
  }, [open, refresh]);

  const generate = async () => {
    generation.current += 1;
    const mine = generation.current;
    const current = () => generation.current === mine;
    const write = startCommitMessage(threadId);
    setGenerating(true);
    setError(null);
    setGenerationOff(false);
    try {
      const generated = await api.generateCommitMessage(threadId, stageAll, paths);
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

  const commit = async (): Promise<boolean> => {
    dropCommitMessage(threadId);
    setBusy("commit");
    setError(null);
    try {
      const result = await api.commit(threadId, message, stageAll, paths);
      setStatus(result.status);
      clearCommitDraft(threadId);
      pushToast({
        title: t("git.committed", { commit: result.short_commit, subject: result.subject }),
        variant: "success",
      });
      return true;
    } catch (cause) {
      setError(describeError(cause));
      return false;
    } finally {
      setBusy(null);
    }
  };

  const push = async () => {
    setBusy("push");
    setError(null);
    try {
      const result = await api.push(threadId, true);
      setStatus(result.status);
      pushToast({
        title: t("git.pushed", { branch: result.branch, upstream: result.upstream }),
        variant: "success",
      });
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setBusy(null);
    }
  };

  const commitAndPush = async () => {
    // One busy state for the whole pair: the button that started it says so
    // until both the commit and the push are done.
    dropCommitMessage(threadId);
    setBusy("both");
    setError(null);
    try {
      const committed = await api.commit(threadId, message, stageAll, paths);
      setStatus(committed.status);
      clearCommitDraft(threadId);
      pushToast({
        title: t("git.committed", { commit: committed.short_commit, subject: committed.subject }),
        variant: "success",
      });
      const pushed = await api.push(threadId, true);
      setStatus(pushed.status);
      pushToast({
        title: t("git.pushed", { branch: pushed.branch, upstream: pushed.upstream }),
        variant: "success",
      });
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setBusy(null);
    }
  };

  // Once the daemon has answered, its status wins: a detached HEAD it reports
  // is a real state, not a reason to fall back to the thread's old branch.
  const detached = status !== null && status.branch === null;
  const branch = status ? status.branch : (summary.branch ?? null);
  const canPush = busy === null && !loading && !detached && branch !== null;
  const replaced = selection?.replaced ?? null;
  const canCommit =
    message.trim().length > 0 &&
    busy === null &&
    !loading &&
    !detached &&
    !selection?.none &&
    replaced === null;
  const runChain = () => {
    dropCommitMessage(threadId);
    chain?.run(message.trim(), stageAll, paths);
  };

  const choice = (offered: boolean) =>
    status && selection?.selectable
      ? {
          offered,
          excluded: new Set(draft.excluded),
          partly: new Set(
            status.staged.paths.filter((path) => status.unstaged.paths.includes(path)),
          ),
          disabled: busy !== null,
          toggle: (path: string) =>
            editCommitDraft(threadId, {
              excluded: draft.excluded.includes(path)
                ? draft.excluded.filter((out) => out !== path)
                : [...draft.excluded, path],
            }),
        }
      : null;
  // Files cannot be chosen from a list that leaves some out; an older daemon
  // that cannot take a choice says nothing of it.
  const tooMany =
    status !== null && status.staged_renames !== undefined && selection?.selectable === false;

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
            {loading && status === null ? (
              <LoadingState label={t("git.reading")} bodyClassName="q-git-status">
                <div className="q-git-meta">
                  <Skeleton width={52} height={9} style={{ marginBlock: 4 }} />
                  <Skeleton width={52} height={9} />
                </div>
                <div className="q-git-changes">
                  {["38%", "54%", "30%"].map((width) => (
                    <div key={width} className="q-git-changes-row">
                      <Skeleton width={72} height={10} style={{ marginBlock: 3 }} />
                      <Skeleton width={width} height={9} />
                    </div>
                  ))}
                </div>
              </LoadingState>
            ) : null}

            {status ? (
              <div className="q-git-status">
                <div className="q-git-meta">
                  {status.operation ? (
                    <span className="q-badge">
                      {t("git.operation", { operation: status.operation.replace("_", "-") })}
                    </span>
                  ) : null}
                  {status.upstream ? (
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
                      onClick={() => void refresh()}
                      disabled={loading}
                    >
                      <RefreshCwIcon
                        className={cn("q-icon s14", loading && "animate-spin")}
                        strokeWidth={1.5}
                        aria-hidden
                      />
                    </button>
                  </Tip>
                </div>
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
                {tooMany ? <p className="q-git-note">{t("git.tooManyToChoose")}</p> : null}
                {selection?.none ? <p className="q-git-note">{t("git.noneChosen")}</p> : null}
                {replaced !== null ? (
                  <p className="q-git-note" role="status">
                    {t("git.replaced", { path: replaced })}
                  </p>
                ) : null}
                {selection && selection.whole.length > 0 ? (
                  <p className="q-git-note">
                    {t("git.takesWhole", { count: selection.whole.length })}
                  </p>
                ) : null}
              </div>
            ) : null}

            <div className="q-field q-field-block">
              <div className="t q-git-label">
                <label htmlFor="git-commit-message">{t("git.commitMessage")}</label>
                <button
                  type="button"
                  className="q-btn ghost"
                  onClick={() => void generate()}
                  disabled={generating || loading || busy !== null || replaced !== null}
                >
                  <PenLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {generating ? t("git.generating") : t("git.generate")}
                </button>
              </div>
              <textarea
                id="git-commit-message"
                className="q-input q-mono"
                rows={4}
                value={message}
                placeholder={t("git.messagePlaceholder")}
                aria-label={t("git.commitMessage")}
                onChange={(event) => editCommitDraft(threadId, { message: event.target.value })}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                    event.preventDefault();
                    if (!canCommit) return;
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
                  editCommitDraft(threadId, { includeUnstaged: event.target.checked })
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
            <Button variant="secondary" onClick={() => void push()} disabled={!canPush}>
              {busy === "push" ? t("git.pushing") : t("git.push")}
            </Button>
            {chain ? (
              <Button onClick={runChain} disabled={!canCommit}>
                <GitCommitHorizontalIcon className="q-icon s14" aria-hidden />
                {chain.label}
              </Button>
            ) : (
              <>
                <Button
                  variant="secondary"
                  onClick={() => void commitAndPush()}
                  disabled={!canCommit}
                >
                  {busy === "both" ? t("git.committingAndPushing") : t("git.commitAndPush")}
                </Button>
                <Button onClick={() => void commit()} disabled={!canCommit}>
                  <GitCommitHorizontalIcon className="q-icon s14" aria-hidden />
                  {busy === "commit" ? t("git.committing") : t("git.commit")}
                </Button>
              </>
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <CreatePullRequestDialog
        summary={summary}
        status={status}
        open={prOpen}
        onOpenChange={setPrOpen}
        onPushed={refresh}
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
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onPushed?: () => void;
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  const api = useMemo(gitActionsApi, []);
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
  }, [open, forgeAnswer, target, hasCandidates]);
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
  const [title, setTitle] = useState(opening.current.title);
  const [body, setBody] = useState("");
  const [base, setBase] = useState(opening.current.base);
  const [draft, setDraft] = useState(false);
  const [repo, setRepo] = useState<ForgeRepoRef | null>(null);
  const [repoError, setRepoError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const [generating, setGenerating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [generationOff, setGenerationOff] = useState(false);
  /** No supported forge remote was found for the workspace. */
  const [noRemote, setNoRemote] = useState(false);

  useEffect(() => {
    if (!open) return;
    setTitle(opening.current.title);
    setBody("");
    setBase(opening.current.base);
    setDraft(false);
    setError(null);
    setGenerationOff(false);
    setRepo(null);
    setRepoError(null);
    setNoRemote(false);
  }, [open]);

  // The forge's answer can land after the dialog opened: the base it names
  // replaces the seeded one (before anyone could have typed a base, since
  // the dialog cannot open a request while it is still asking).
  useEffect(() => {
    if (open && !confirming) setBase(opening.current.base);
  }, [open, confirming]);
  const targetRepo = confirming ? null : (prBase?.repo ?? null);
  const hasTarget = target !== null;
  useEffect(() => {
    if (!open) return;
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
  }, [open, summary.workspace_path, hasTarget, targetRepo, confirming, confirmError]);

  const generate = async () => {
    setGenerating(true);
    setError(null);
    setGenerationOff(false);
    try {
      const text: PullRequestText = await api.generatePullRequest(
        summary.thread_id,
        base.trim() || null,
        false,
        prBase?.remote ?? null,
      );
      if (!text.title && !text.body) {
        setGenerationOff(true);
      } else {
        setTitle(text.title || title);
        setBody(text.body);
      }
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setGenerating(false);
    }
  };

  const create = async () => {
    if (!repo || inFlight.current) return;
    inFlight.current = true;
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
        target
          ? {
              branch: target.branch,
              push_remote: target.remote,
              push_url: target.url,
              // Pinned like the button's own open: a changed upstream refuses
              // it rather than opening on another repository.
              ...(prBase?.repo ? { base_repo: prBase.repo } : {}),
            }
          : null,
      );
      pushToast({
        title: t("pullRequest.opened", {
          ref: `${pr.summary.repo.owner}/${pr.summary.repo.repo}#${pr.summary.number}`,
        }),
        variant: "success",
      });
      onPushed?.();
      onOpenChange(false);
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("pullRequest.title")}</DialogTitle>
          <DialogDescription>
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
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="q-field q-field-block">
            <div className="t q-git-label">
              <label htmlFor="git-pr-title">{t("pullRequest.titleField")}</label>
              <button
                type="button"
                className="q-btn ghost"
                onClick={() => void generate()}
                disabled={generating || busy}
              >
                <PenLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {generating ? t("git.generating") : t("git.generate")}
              </button>
            </div>
            <input
              id="git-pr-title"
              className="q-input"
              value={title}
              aria-label={t("pullRequest.titleLabel")}
              onChange={(event) => setTitle(event.target.value)}
            />
          </div>

          <label className="q-field q-field-block">
            <span className="t">{t("pullRequest.description")}</span>
            <textarea
              className="q-input"
              rows={5}
              value={body}
              aria-label={t("pullRequest.descriptionLabel")}
              onChange={(event) => setBody(event.target.value)}
            />
          </label>

          <div className="q-git-pr-fields">
            <label className="q-field q-field-block">
              <span className="t">{t("pullRequest.base")}</span>
              <input
                className="q-input q-mono"
                value={base}
                aria-label={t("pullRequest.base")}
                onChange={(event) => setBase(event.target.value)}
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
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            {t("common:cancel")}
          </Button>
          <Button
            onClick={() => void create()}
            disabled={busy || !repo || !title.trim() || !base.trim()}
          >
            {busy ? t("pullRequest.opening") : t("pullRequest.open")}
          </Button>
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
    fieldLabel: string;
    actionLabel: string;
    note?: string;
    onCreate: (name: string) => void;
  };
  onCancel: () => void;
  onContinue: () => void;
}) {
  // `null` until the person types: the suggestion may arrive after the dialog.
  const [typed, setTyped] = useState<string | null>(null);
  useEffect(() => {
    if (!open) setTyped(null);
  }, [open]);
  const name = (typed ?? newBranch?.suggested ?? "").trim();
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onCancel()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        {newBranch ? (
          <DialogBody>
            <label className="q-field q-field-block">
              <span className="t">{newBranch.fieldLabel}</span>
              <input
                className="q-input q-mono"
                value={typed ?? newBranch.suggested}
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                onChange={(event) => setTyped(event.target.value)}
              />
              {newBranch.note ? <span className="s">{newBranch.note}</span> : null}
            </label>
          </DialogBody>
        ) : null}
        <DialogFooter className={newBranch ? "flex-wrap" : undefined}>
          <Button variant="ghost" onClick={onCancel}>
            {cancelLabel}
          </Button>
          <Button variant={newBranch ? "secondary" : undefined} onClick={onContinue}>
            {continueLabel}
          </Button>
          {newBranch ? (
            <Button onClick={() => newBranch.onCreate(name)} disabled={!name}>
              {newBranch.actionLabel}
            </Button>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
