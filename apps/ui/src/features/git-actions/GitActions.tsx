import {
  ArrowDownToLineIcon,
  ChevronDownIcon,
  CloudUploadIcon,
  ExternalLinkIcon,
  GitCommitHorizontalIcon,
  GitPullRequestIcon,
} from "lucide-react";
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { BusyIcon } from "@/components/common/BusyIcon";
import { SwapLabel } from "@/components/common/SwapLabel";

import {
  CreatePullRequestDialog,
  GitActionsDialog,
  GitDefaultBranchConfirmDialog,
} from "@/components/shell/lazyDialogs";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { CollapsedLabelTip } from "@/components/ui/tips";
import { ForgeApi, forgeLabel } from "@/features/forge/store";
import { notifyThreadLinks } from "@/features/forge/threadLinks";
import { useMissingWorktree } from "@/features/worktrees/missingWorktree";
import type { GitTarget, GitThreadStatus, ThreadSummary } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import { usePress } from "@/hooks/use-press";
import { setBounded } from "@/lib/boundedMap";
import { joinSentences } from "@/lib/i18n/sentences";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { navigate, openThread, pushToast, useApp } from "@/lib/store/appStore";
import { stableThreadId } from "@/lib/store/machines";
import { cn } from "@/lib/utils";

import {
  atPin,
  type ChainDeps,
  type ChainDone,
  type ChainOutcome,
  chainTarget,
  describeError,
  isConflict,
  NO_MESSAGE,
  pullTarget,
  runGitChain,
} from "./chain";
import {
  buildMenuItems,
  CHAIN_LABEL,
  CHAIN_STEPS,
  changesKey,
  type ForgeContext,
  forkBaseName,
  type GitChainAction,
  type GitMenuItem,
  hasChanges,
  isNotARepository,
  type MenuReason,
  type Moved,
  movedFrom,
  movedSince,
  openingMayPush,
  placeKey,
  pullRequestBase,
  pushDefaultUnknown,
  pushesToDefaultBranch,
  type QuickAction,
  type QuickLabel,
  resolveQuickAction,
  sameDestination,
  unreadAction,
  unreadMenu,
} from "./logic";
import { fetchText, placeText } from "./place";
import {
  askGitQuestion,
  carryExclusions,
  clearCommitDraft,
  editCommitDraft,
  endGitAction,
  type GitActionsApi,
  type GitQuestion,
  gitActionsApi,
  gitThreadKey,
  noteUnreadPush,
  requestTo,
  sentCommitDraft,
  setGitStep,
  startGitAction,
  useGitQuestions,
  useGitStep,
} from "./store";
import { findOpenPullRequest, useGitRepoState } from "./useGitRepoState";

/** A chain and the status and forge answer it was decided from. */
type Pinned = { action: GitChainAction; status: GitThreadStatus; forge: ForgeContext };

/** Every action and step the button can name; it is as wide as the longest. */
const ACTIONS = [
  "commit",
  "commitPush",
  "commitPushPr",
  "push",
  "pushPr",
  "createPr",
  "viewPr",
  "pull",
] as const satisfies readonly QuickLabel[];
const STEPS = [
  "generating_message",
  "committing",
  "pushing",
  "pulling",
  "creating_branch",
  "generating_pr",
  "opening_pr",
  "checking_pr",
] as const;

/**
 * Threads whose folder turned out to be no repository: their header draws no
 * button that would go away again once the status is read.
 */
const notRepositories = new Map<string, true>();

/** A failure stays up long enough to read what finished and what did not. */
const FAILURE_TOAST_MS = 15_000;

/**
 * The daemon's own words, and what is different now where that is known. Both: only
 * the daemon can say how to look at the staging it kept.
 */
const withRefusal = (error: string, refusal: { text: string | null } | null): string =>
  refusal?.text ? joinSentences([sentence(error), refusal.text]) : error;

/** Ends a message from git or the forge as a sentence, so a note can follow it. */
function sentence(text: string): string {
  const trimmed = text.trim();
  return /[.!?。！？]$/u.test(trimmed) ? trimmed : `${trimmed}.`;
}

function quickIcon(label: QuickLabel): ReactNode {
  const className = "q-icon s14";
  switch (label) {
    case "commit":
      return <GitCommitHorizontalIcon className={className} strokeWidth={1.5} aria-hidden />;
    case "commitPush":
    case "push":
      return <CloudUploadIcon className={className} strokeWidth={1.5} aria-hidden />;
    case "pull":
      return <ArrowDownToLineIcon className={className} strokeWidth={1.5} aria-hidden />;
    case "viewPr":
      return <ExternalLinkIcon className={className} strokeWidth={1.5} aria-hidden />;
    default:
      return <GitPullRequestIcon className={className} strokeWidth={1.5} aria-hidden />;
  }
}

/**
 * The thread's git button and the dialogs it may hand over to.
 *
 * One click runs the chain the branch needs, like T3 Code's git action: commit
 * with a generated message, push with an upstream, open a pull request with a
 * generated title and body, or view the request that is already open. The
 * button shows each step while it runs; a failure stops the chain and names
 * the step, git's or the forge's reason, and what had already finished. The
 * chevron keeps every step on its own. Dialogs appear only off the happy path:
 * generation is off, the repository has no default branch, or a push would go
 * straight to the default branch, which can move the work to a new branch
 * instead. A clean branch behind its remote offers a fast-forward pull.
 *
 * Whatever asks something (a question, the panel, a pull request being written)
 * holds the status it asked about. When the branch, its latest commit or its
 * remote is another one by then, it says so and offers to look again; it never
 * goes on with what nobody has seen.
 *
 * `showButton` is off on the phone, where the thread menu opens the panel.
 * `paused` keeps the button in its place, but does nothing, while an approval
 * waits for its answer.
 */
export function GitActions(props: GitActionsProps) {
  // Everything it holds (a question, a chain's panel, a pull request being
  // written) was asked for one thread: another thread starts without it.
  return <ThreadGitActions key={gitThreadKey(props.summary)} {...props} />;
}

type GitActionsProps = {
  summary: ThreadSummary;
  showButton: boolean;
  paused?: boolean;
  panelOpen: boolean;
  onPanelOpenChange: (open: boolean) => void;
  git?: GitActionsApi;
  forgeApi?: () => ForgeApi;
};

function ThreadGitActions({
  summary,
  showButton,
  paused = false,
  panelOpen,
  onPanelOpenChange,
  git: gitOverride,
  forgeApi: forgeOverride,
}: GitActionsProps) {
  const { t } = useTranslation(["dialogs", "common"]);
  // The thread's own computer, also once another one is in front.
  const machine = useApp((state) => state.focus);
  const git = useMemo(() => gitOverride ?? gitActionsApi(machine), [gitOverride, machine]);
  const forgeApi = useMemo(
    () => forgeOverride ?? (() => new ForgeApi(requestTo(machine))),
    [forgeOverride, machine],
  );
  const threadId = summary.thread_id;
  const thread = gitThreadKey(summary);
  // The strip above the composer brings a removed worktree back (ADR-264);
  // the status is read again when it has.
  const missing = useMissingWorktree(threadId) !== null;
  /** A chain waiting for "push to the default branch?", with the status it was decided from. */
  const [confirming, setConfirming] = useState<Pinned | null>(null);
  /**
   * A pull request the chain left to the person, at the commit the chain ended
   * with; `reads` is how many statuses had been read by then, all older.
   */
  const [prDetails, setPrDetails] = useState<{
    status: GitThreadStatus;
    forge: ForgeContext;
    reads: number;
  } | null>(null);
  const repoState = useGitRepoState({
    threadId,
    thread,
    machine,
    workspace: summary.workspace_path,
    activity: `${summary.last_activity}\u0000${summary.agent_state}\u0000${missing}`,
    // On the phone, only while a question has to notice that things moved.
    enabled: showButton || confirming !== null || prDetails !== null,
    git,
    forge: forgeApi,
  });
  const { status, statusError, unread: pushUnread, reads, forge, refresh, look } = repoState;

  const notRepository = !status && isNotARepository(statusError);
  useEffect(() => {
    if (notRepository) setBounded(notRepositories, thread, true, 200);
    else if (status) notRepositories.delete(thread);
  }, [notRepository, status, thread]);

  const step = useGitStep(thread);
  const phase = step ?? null;
  // Whatever ran, here or before this button was mounted, changed the status.
  const running = step !== undefined;
  const wasRunning = useRef(running);
  useEffect(() => {
    if (wasRunning.current && !running) void refresh(true);
    wasRunning.current = running;
  }, [running, refresh]);
  /**
   * The chain the panel continues once the person writes a message, or
   * mends the commit that failed with `error`.
   */
  const [panelChain, setPanelChain] = useState<
    (Pinned & { error?: string; leftOut?: true }) | null
  >(null);
  /** The name typed for a new branch, until the branch is there. */
  const branchName = useFormDraft(["new-branch", summary.host, threadId]);

  /** What the person saw before they look again, for the panel to hold it against. */
  const [lookedFrom, setLookedFrom] = useState<GitThreadStatus | null>(null);
  /** Opens the panel on the workspace as it is now, for a person to look again. */
  const lookAgain = (from: GitThreadStatus | null) => {
    setLookedFrom(from);
    setConfirming(null);
    setPrDetails(null);
    setPanelChain(null);
    onPanelOpenChange(true);
  };

  useGitQuestions(thread, (question) => {
    if (question.kind === "look") {
      lookAgain(question.from ?? null);
      return;
    }
    if (question.kind === "details") {
      setPrDetails({ status: question.status, forge: question.forge, reads });
      return;
    }
    const { kind: _, ...chain } = question;
    setPanelChain(chain);
    onPanelOpenChange(true);
  });
  const openThisThread = useCallback(
    () => openThread(stableThreadId(threadId, machine)),
    [threadId, machine],
  );
  /** Asks on this thread; from another one, a toast names it and opens it. */
  const ask = useCallback(
    (question: Exclude<GitQuestion, { kind: "look" }>) => {
      if (askGitQuestion(thread, question)) return;
      pushToast({
        title: t(`gitButton.unfinished.${question.kind}`, {
          thread: summary.title.trim() || t("gitButton.unfinished.untitled"),
        }),
        variant: "info",
        ttlMs: FAILURE_TOAST_MS,
        action: { label: t("gitButton.unfinished.open"), onClick: openThisThread },
      });
    },
    [openThisThread, summary.title, t, thread],
  );

  const deps: ChainDeps = useMemo(
    () => ({
      // The one-click chain always gets words: a model's, or plain ones from
      // the change when no model can write them (generation off, an agent
      // rein does not run for text). The toast says which.
      generateCommitMessage: (id, includeUnstaged, expect, paths, whole) =>
        git.writeCommitMessage(id, includeUnstaged, paths ?? null, true, expect, whole),
      commit: (id, message, includeUnstaged, expect, paths, whole) =>
        git.commit(id, message, includeUnstaged, paths ?? null, expect, whole),
      push: (id, setUpstream, expect) => git.push(id, setUpstream, expect),
      generatePullRequest: (id, base, baseRemote, expect) =>
        git.generatePullRequest(id, base, true, baseRemote, expect),
      findOpenPr: (repo, branch, headOwner, base) =>
        findOpenPullRequest(forgeApi(), repo, branch, headOwner, base),
      openPr: (id, repo, title, body, base, expect) =>
        forgeApi().openPr(id, repo, title, body, base, false, expect),
    }),
    [git, forgeApi],
  );

  const shown = useCallback(
    (error: string) => (error === NO_MESSAGE ? t("git.failed") : error),
    [t],
  );

  /**
   * Why the daemon refused a write pinned to `pin`, from a status read after it:
   * what changed, in words. Null when nothing did, and it refused for another
   * reason; without words when the status cannot be read either.
   */
  const whyRefused = useCallback(
    async (pin: GitTarget, pulls = false): Promise<{ text: string | null } | null> => {
      const now = await git.status(threadId).catch(() => null);
      if (!now) return { text: null };
      const moved = movedFrom(pin, now);
      const from = now.push_target;
      if (!moved && pulls && from && from.fetch_url !== pin.fetch_url) {
        const url = from.fetch_url ?? from.url;
        return { text: t("gitButton.refused.fetch", { branch: pin.branch, url }) };
      }
      if (!moved) return null;
      if (moved === "branch") {
        return {
          text: now.branch
            ? t("gitButton.refused.branch", { before: pin.branch, now: now.branch })
            : t("gitButton.refused.detached", { before: pin.branch }),
        };
      }
      return { text: t(`gitButton.refused.${moved}`, { branch: pin.branch }) };
    },
    [git, t, threadId],
  );
  /** Opens the panel on this thread, now or once it is on screen again. */
  const lookAction = useCallback(
    (question: GitQuestion) => ({
      label: t("git.lookAgain"),
      onClick: () => {
        if (!askGitQuestion(thread, question)) openThisThread();
      },
    }),
    [openThisThread, t, thread],
  );

  /** What finished before the chain stopped, in one sentence. */
  const finishedNote = useCallback(
    (done: ChainDone, failedAt: "push" | "pr" | null): string | null => {
      if (failedAt === "push" && done.commit) {
        return t("gitButton.after.committedNotPushed", { commit: done.commit.short_commit });
      }
      if (failedAt === "pr" && done.push) {
        return t("gitButton.after.pushedNoPr", { branch: done.push.branch });
      }
      if (failedAt === "pr" && done.commit) {
        return t("gitButton.after.committedNoPr", { commit: done.commit.short_commit });
      }
      return null;
    },
    [t],
  );

  /** A success toast for the steps that finished. */
  const announce = useCallback(
    (done: ChainDone) => {
      // Said quietly, once: which words were written from the change.
      const plain = done.plainText?.message
        ? t("gitButton.after.plainMessage")
        : done.plainText?.pr
          ? t("gitButton.after.plainPr")
          : null;
      const withPlain = (text: string | undefined) =>
        plain ? (text ? `${sentence(text)} ${plain}` : plain) : text;
      if (done.existingPr) {
        const pr = done.existingPr;
        const description = withPlain(
          done.push
            ? t("git.pushed", { branch: done.push.branch, upstream: done.push.upstream })
            : undefined,
        );
        pushToast({
          title: t("gitButton.alreadyOpen", {
            ref: `${pr.repo.owner}/${pr.repo.repo}#${pr.number}`,
          }),
          ...(description ? { description } : {}),
          variant: "info",
          action: {
            label: t("gitButton.viewPr"),
            onClick: () => void openExternalUrl(pr.web_url),
          },
        });
        return;
      }
      if (done.pr) {
        const pr = done.pr.summary;
        pushToast({
          title: t("pullRequest.opened", { ref: `${pr.repo.owner}/${pr.repo.repo}#${pr.number}` }),
          description: withPlain(pr.title) ?? pr.title,
          variant: "success",
          action: {
            label: t("gitButton.viewPr"),
            onClick: () => void openExternalUrl(pr.web_url),
          },
        });
        return;
      }
      if (done.push) {
        const description = [
          done.commit
            ? withPlain(
                t("git.committed", {
                  commit: done.commit.short_commit,
                  subject: done.commit.subject,
                }),
              )
            : null,
          done.push.status_unavailable ? t("git.pushedUnread") : null,
        ].filter((text) => text != null);
        pushToast({
          title: t("git.pushed", { branch: done.push.branch, upstream: done.push.upstream }),
          ...(description.length > 0 ? { description: joinSentences(description) } : {}),
          variant: "success",
        });
        return;
      }
      if (done.commit) {
        const description = withPlain(undefined);
        pushToast({
          title: t("git.committed", {
            commit: done.commit.short_commit,
            subject: done.commit.subject,
          }),
          ...(description ? { description } : {}),
          variant: "success",
        });
      }
    },
    [t],
  );

  const report = useCallback(
    (
      action: GitChainAction,
      pinned: GitThreadStatus,
      pinnedForge: ForgeContext,
      outcome: ChainOutcome,
      written: boolean,
      refusal: { text: string | null } | null,
    ) => {
      switch (outcome.kind) {
        case "done":
          announce(outcome.done);
          return;
        case "failed": {
          const note = outcome.uncertain
            ? t(outcome.step === "commit" ? "git.commitUnconfirmed" : "git.pushUnconfirmed")
            : finishedNote(outcome.done, outcome.step === "commit" ? null : outcome.step);
          if (outcome.uncertain) void refresh(true);
          const error = withRefusal(shown(outcome.error), refusal);
          const question = {
            kind: "message",
            action,
            status: pinned,
            forge: pinnedForge,
            error,
          } as const;
          const again = written && outcome.step === "commit";
          pushToast({
            title: outcome.uncertain ? t("git.unconfirmed") : t(`gitButton.failed.${outcome.step}`),
            // One paragraph: git's reason, then what had already finished.
            description: note ? `${sentence(error)} ${note}` : error,
            variant: "error",
            ttlMs: FAILURE_TOAST_MS,
            // The message the person wrote is still in the panel's draft.
            // After a refusal it is a look at what is there now, never a retry.
            ...(refusal
              ? {
                  action: lookAction(
                    again
                      ? question
                      : {
                          kind: "look",
                          from: outcome.refused ? atPin(pinned, outcome.refused) : pinned,
                        },
                  ),
                }
              : again
                ? { action: { ...lookAction(question), label: t("gitButton.editMessage") } }
                : {}),
          });
          return;
        }
        case "needs_message":
          // Nothing ran yet: the panel continues the same chain, from the
          // same status, once the person writes the message. It commits
          // everything, as the click asked.
          editCommitDraft(thread, { includeUnstaged: true });
          ask({ kind: "message", action, status: pinned, forge: pinnedForge });
          return;
        case "needs_pr_details":
          announce(outcome.done);
          ask({ kind: "details", status: outcome.status, forge: pinnedForge });
          return;
      }
    },
    [announce, ask, finishedNote, lookAction, refresh, shown, t, thread],
  );

  /**
   * Runs `action` decided from `pinned` (the status the button showed when
   * it was chosen) and `pinnedForge` (the forge's answer then, which names a
   * fork's confirmed main project); a confirmation or the panel hands both
   * back, so a continuation never re-decides from newer ones.
   */
  const runChain = useCallback(
    async (
      action: GitChainAction,
      options: {
        message?: string;
        includeUnstaged?: boolean;
        paths?: string[] | null;
        whole?: string[];
        confirmed?: boolean;
        pinned?: GitThreadStatus;
        pinnedForge?: ForgeContext;
      } = {},
    ) => {
      const pinned = options.pinned ?? status;
      const pinnedForge = options.pinnedForge ?? forge;
      if (!pinned || running || status?.index_lock || pinned.index_lock) return;
      // Opening alone can still push when the remote probe finds missing commits.
      const mayPush = action === "pr" && openingMayPush(pinned.push_target);
      if (!options.confirmed && (mayPush || pushesToDefaultBranch(pinned, action, pinnedForge))) {
        setConfirming({ action, status: pinned, forge: pinnedForge });
        return;
      }
      const sent = sentCommitDraft(thread);
      // The button takes every file and writes the message itself. Files left
      // out in the panel are left out of the next commit, whoever starts it, on
      // whatever branch: the panel shows them, and carries on from there. One
      // that is not among the changes counts too, as it can be by the commit.
      if (
        options.message === undefined &&
        CHAIN_STEPS[action].includes("commit") &&
        (sent.draft?.excluded.length ?? 0) > 0
      ) {
        ask({ kind: "message", action, status: pinned, forge: pinnedForge, leftOut: true });
        return;
      }
      if (!startGitAction(thread)) return;
      try {
        const outcome = await runGitChain(
          deps,
          {
            threadId,
            action,
            status: pinned,
            forge: pinnedForge,
            ...(options.message ? { message: options.message } : {}),
            ...(options.includeUnstaged === undefined
              ? {}
              : { includeUnstaged: options.includeUnstaged }),
            ...(options.paths ? { paths: options.paths, whole: options.whole ?? [] } : {}),
          },
          (next) => setGitStep(thread, next),
        );
        if (outcome.done.pr || outcome.done.existingPr) notifyThreadLinks(threadId);
        // The panel's draft is done when it was what the commit was sent with, and
        // only as far as it was. One the button wrote a message for used none of it.
        if (outcome.done.commit && options.message !== undefined) clearCommitDraft(thread, sent);
        if (outcome.done.push?.status_unavailable) noteUnreadPush(thread);
        const refusal =
          outcome.kind === "failed" && outcome.refused ? await whyRefused(outcome.refused) : null;
        report(action, pinned, pinnedForge, outcome, options.message !== undefined, refusal);
      } finally {
        endGitAction(thread);
      }
    },
    [ask, deps, forge, report, running, status, thread, threadId, whyRefused],
  );

  /** Runs one step that is no chain, with its words on the button. */
  const runStep = async <T,>(
    step: "pulling" | "creating_branch",
    from: GitThreadStatus,
    pin: GitTarget,
    work: () => Promise<T>,
  ): Promise<T | null> => {
    if (!startGitAction(thread, step)) return null;
    try {
      return await work();
    } catch (cause) {
      const refusal = isConflict(cause) ? await whyRefused(pin, step === "pulling") : null;
      pushToast({
        title: t(step === "pulling" ? "gitButton.failed.pull" : "gitButton.failed.branch"),
        description: withRefusal(shown(describeError(cause)), refusal),
        variant: "error",
        ttlMs: FAILURE_TOAST_MS,
        ...(refusal ? { action: lookAction({ kind: "look", from }) } : {}),
      });
      return null;
    } finally {
      endGitAction(thread);
    }
  };

  const pull = () => {
    const target = status && pullTarget(status);
    if (!status || !target) return;
    void runStep("pulling", status, target, async () => {
      await git.pull(threadId, target);
      pushToast({
        title: t("gitButton.pulled", {
          branch: target.branch,
          upstream: `${target.push_remote}/${target.branch}`,
        }),
        variant: "success",
      });
    });
  };

  /**
   * Leaves the default branch for `name` and runs the chain from there. The
   * chain is pinned to the status of the new branch, so nothing it writes can
   * reach the branch it left; a branch that could not be made runs nothing. The
   * new branch starts at the commit the question was about, not at one that
   * landed while it was made. It must push to the place the question was about,
   * too: a setting of the old branch (`branch.main.pushRemote`) does not come
   * along, and what was meant for a private remote could end up in a public one.
   */
  const continueOnNewBranch = async (pending: Pinned, name: string) => {
    const target = chainTarget(pending.status, "push");
    if (!target) return;
    // The question follows workspace updates until the press. A checkout
    // hook can change even a clean tree before Git returns the new status.
    const before = status ?? pending.status;
    const created = await runStep("creating_branch", pending.status, target, () =>
      git.createBranch(threadId, name, target),
    );
    if (!created) return;
    branchName.clear();
    carryExclusions(thread, target.branch, created.branch ?? name);
    const to = created.push_target ?? null;
    if ((to?.remote ?? null) !== target.push_remote || (to?.url ?? null) !== target.push_url) {
      const words = (remote: string | null, url: string | null) =>
        remote ? `${remote}${url ? ` (${url})` : ""}` : t("gitButton.elsewhere.nowhere");
      pushToast({
        title: t("gitButton.elsewhere.title"),
        description: t("gitButton.elsewhere.body", {
          branch: name,
          now: words(to?.remote ?? null, to?.url ?? null),
          before: words(target.push_remote, target.push_url),
        }),
        variant: "error",
        ttlMs: FAILURE_TOAST_MS,
        action: lookAction({ kind: "look", from: pending.status }),
      });
      return;
    }
    const pinned =
      target.head_commit === undefined
        ? created
        : { ...created, branch: name, head_commit: target.head_commit };
    // Older daemons cannot rule out a replacement past the last visible path.
    const incomplete = [created.staged, created.unstaged, created.untracked].some(
      (list) => list.truncated && !list.digest,
    );
    if (incomplete || changesKey(before) !== changesKey(created)) {
      const reason = t("gitButton.confirm.checkFiles");
      if (hasChanges(created)) {
        ask({
          kind: "message",
          action: "commit_push_pr",
          status: pinned,
          forge: pending.forge,
          error: reason,
        });
      } else {
        pushToast({
          title: reason,
          variant: "info",
          action: lookAction({ kind: "look", from: before }),
        });
      }
      return;
    }
    void runChain(hasChanges(created) ? "commit_push_pr" : "push_pr", {
      confirmed: true,
      pinned,
      pinnedForge: pending.forge,
    });
  };

  const live = resolveQuickAction(status, forge, statusError);
  const quick = pushUnread ? unreadAction(live) : live;
  const items = buildMenuItems(status, forge, phase !== null);
  const menuItems = pushUnread ? unreadMenu(items) : items;
  /** What is not as it was in the question on screen, or in the request being written. */
  const confirmMoved = confirming && status ? movedSince(confirming.status, status) : null;
  const detailsMoved: Moved | null =
    prDetails && status && reads > prDetails.reads ? movedSince(prDetails.status, status) : null;
  /** The main project a fork's pull request opens on, named in the labels. */
  const intoRepo = forkBaseName(forge);

  /** A chain's words; one that opens a pull request in a fork names the main project. */
  const actionText = (label: QuickLabel, from: ForgeContext = forge): string => {
    const into = forkBaseName(from);
    if (into && (label === "commitPushPr" || label === "pushPr" || label === "createPr")) {
      return t(`gitButton.actionInto.${label}`, { repo: into });
    }
    return t(`gitButton.action.${label}`);
  };

  const reasonText = (reason: MenuReason): string => {
    if (reason === "indexLocked") return t("git.indexLocked", { path: status?.index_lock });
    if (reason === "noAccount" && forge.kind === "no_account") {
      return t("gitButton.reason.noAccount", { forge: forgeLabel(forge.repo.forge) });
    }
    if (reason === "forgeError" && forge.kind === "error") return shown(forge.message);
    if (reason === "forgeElsewhere" && forge.kind === "none" && forge.pushRemote) {
      return t("gitButton.reason.forgeElsewhere", { remote: forge.pushRemote });
    }
    const prBase = status?.push_target ? pullRequestBase(status.push_target, forge) : null;
    const base =
      prBase?.branch && intoRepo
        ? `${intoRepo}:${prBase.branch}`
        : (prBase?.branch ?? status?.default_branch);
    if (reason === "noCommits" && base) {
      return t("gitButton.reason.noCommitsAhead", { base });
    }
    return t(`gitButton.reason.${reason}`);
  };

  const hintText = (action: QuickAction): string | null => {
    if (action.kind !== "hint") return null;
    if (action.hint === "indexLocked") return t("git.indexLocked", { path: status?.index_lock });
    if (action.hint === "unavailable" && statusError) {
      return t("gitButton.hint.unavailableBecause", { error: shown(statusError) });
    }
    return t(`gitButton.hint.${action.hint}`);
  };

  const onQuick = () => {
    if (phase !== null || paused) return;
    if (quick.kind === "run") void runChain(quick.action);
    else if (quick.kind === "view_pr") void openExternalUrl(quick.url);
    else if (quick.kind === "pull") pull();
  };

  const onMenuItem = (item: GitMenuItem) => {
    if (item.disabledReason) return;
    switch (item.id) {
      case "commit":
        setPanelChain(null);
        onPanelOpenChange(true);
        return;
      case "pull":
        pull();
        return;
      case "push":
        void runChain("push");
        return;
      case "pr":
        void runChain(item.action);
        return;
      case "view_pr":
        void openExternalUrl(item.url);
        return;
    }
  };

  const press = usePress();
  /** What a press on the button, or on a row of its menu, says yes to. */
  const asked = JSON.stringify([
    placeKey(status),
    changesKey(status),
    intoRepo,
    pushUnread,
    paused,
    phase !== null,
  ]);
  const mainLabel = phase !== null ? t(`gitButton.phase.${phase}`) : actionText(quick.label);
  /** Why pressing it does nothing now, for its tooltip; null while it works. */
  const idleReason =
    phase !== null ? null : paused ? t("gitButton.hint.approval") : hintText(quick);
  /** What it takes along and where that goes, before anybody presses. */
  const fetches = status && fetchText(t, status);
  const place =
    !status || phase !== null
      ? null
      : quick.kind === "run"
        ? placeText(t, status)
        : quick.kind === "pull"
          ? fetches
          : null;

  const button = showButton ? (
    <fieldset
      className={cn("q-git-split", phase !== null && "busy")}
      aria-label={t("gitButton.group")}
    >
      {/* One button for every state: it keeps its place, its width and the
          keyboard focus while a chain runs through its steps. */}
      <CollapsedLabelTip
        label={mainLabel}
        reason={idleReason ?? (place ? `${mainLabel}: ${place}` : null)}
      >
        <button
          type="button"
          className={cn("q-btn q-git-part main", idleReason && "off")}
          aria-disabled={phase !== null || idleReason !== null || undefined}
          aria-live={phase !== null ? "polite" : undefined}
          {...press.button(JSON.stringify([quick, asked]), { onClick: onQuick })}
        >
          {phase !== null ? <BusyIcon /> : quickIcon(quick.label)}
          <SwapLabel
            className="q-clabel"
            labels={[
              mainLabel,
              ...ACTIONS.map((label) => actionText(label)),
              ...STEPS.map((name) => t(`gitButton.phase.${name}`)),
            ]}
          />
        </button>
      </CollapsedLabelTip>
      <Menu
        onOpenChange={(open) => {
          // The menu is where a person looks for the PR, and for what the
          // remote has: ask both again.
          if (open) void look();
        }}
      >
        <MenuTrigger
          className="q-btn q-git-part menu"
          aria-label={t("gitButton.options")}
          disabled={phase !== null || paused}
        >
          <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
        <MenuContent align="end" className="min-w-56">
          {menuItems.map((item) => (
            <MenuItem
              key={item.id}
              icon={
                item.id === "commit" ? (
                  <GitCommitHorizontalIcon />
                ) : item.id === "pull" ? (
                  <ArrowDownToLineIcon />
                ) : item.id === "push" ? (
                  <CloudUploadIcon />
                ) : item.id === "view_pr" ? (
                  <ExternalLinkIcon />
                ) : (
                  <GitPullRequestIcon />
                )
              }
              disabled={item.disabledReason !== null}
              {...(item.disabledReason
                ? { description: reasonText(item.disabledReason) }
                : item.id === "pull" && fetches
                  ? { description: fetches }
                  : {})}
              {...press.item(JSON.stringify([item, asked]), () => onMenuItem(item))}
            >
              {item.id === "pr" && intoRepo
                ? t("gitButton.menu.prInto", { repo: intoRepo })
                : t(`gitButton.menu.${item.id}`)}
            </MenuItem>
          ))}
        </MenuContent>
      </Menu>
    </fieldset>
  ) : null;

  const confirmBranch = confirming?.status.branch ?? "";
  // In a fork the push updates the fork's own default branch; say whose.
  const confirmTarget = confirming?.status.push_target ?? null;
  const possiblePush =
    confirming?.action === "pr" && openingMayPush(confirmTarget)
      ? actionText("createPr", confirming.forge)
      : null;
  const confirmRepo =
    confirming && forkBaseName(confirming.forge) ? (confirmTarget?.repo ?? null) : null;
  // The push repository's default is not known yet (split fetch and push
  // URLs, forge still loading or failed): say so instead of claiming it.
  const confirmUnknownRepo =
    confirming && confirmTarget && pushDefaultUnknown(confirmTarget, confirming.forge)
      ? (confirmTarget.repo ?? null)
      : null;

  /** Where the chain opens a pull request once it has pushed; null when it opens none. */
  const confirmInto =
    confirming && confirmTarget && CHAIN_STEPS[confirming.action].includes("pr")
      ? pullRequestBase(confirmTarget, confirming.forge).repo
      : null;
  const into = confirmInto && `${confirmInto.owner}/${confirmInto.repo}`;

  // The question can be on screen before the forge has answered; the new
  // branch is offered as soon as it says a pull request can be opened.
  const confirmForge = confirming?.forge.kind === "ready" ? confirming.forge : forge;
  const branchFrom =
    !possiblePush && confirming?.status.suggested_branch && confirmForge.kind === "ready"
      ? confirmForge
      : null;

  /** Commits of the default branch that would go along, when known. */
  const unpushed =
    confirmTarget && !confirmTarget.counts_unknown && confirmTarget.remote_branch_exists
      ? confirmTarget.ahead
      : 0;

  // Unlike an action without a commit, opening a PR on a new branch also commits the worktree.
  // Count a partly staged file once, using the latest list while the question is open.
  let commitsFiles: string | null = null;
  const isCommitNew = confirming !== null && !CHAIN_STEPS[confirming.action].includes("commit");
  if (branchFrom && isCommitNew && !confirmMoved) {
    const work = status ?? confirming.status;
    const lists = [work.staged, work.unstaged, work.untracked];
    if (lists.some((list) => list.truncated || list.count !== list.paths.length)) {
      commitsFiles = t("gitButton.confirm.commitFilesUnknown");
    } else if (hasChanges(work)) {
      const count = new Set(lists.flatMap((list) => list.paths)).size;
      commitsFiles = t("gitButton.confirm.commitFiles", { count });
    }
  }

  const unread = !status && statusError === null;
  if (notRepository || (unread && notRepositories.has(thread)) || status?.missing_worktree) {
    return null;
  }

  return (
    <>
      {button}
      <GitActionsDialog
        summary={summary}
        open={panelOpen}
        before={lookedFrom}
        onOpenChange={(open) => {
          if (!open) {
            setPanelChain(null);
            setLookedFrom(null);
            // A commit or push made in the panel changes what the button offers.
            if (showButton) void refresh(true);
          }
          onPanelOpenChange(open);
        }}
        {...(panelChain
          ? {
              chain: {
                label: actionText(CHAIN_LABEL[panelChain.action], panelChain.forge),
                status: panelChain.status,
                // Looked at again: the chain goes on from what is shown now, or
                // ends when that is another branch or remote, which would need
                // the button's own questions again.
                onSeen: (seen: GitThreadStatus) =>
                  setPanelChain((current) => {
                    if (!current || !sameDestination(current.status, seen)) return null;
                    const { error: _, ...rest } = current;
                    return { ...rest, status: seen };
                  }),
                ...(panelChain.error
                  ? { error: panelChain.error }
                  : panelChain.leftOut
                    ? { notice: t("gitButton.leftOut") }
                    : {
                        notice: t("gitButton.needsMessage"),
                        openSettings: () => {
                          setPanelChain(null);
                          onPanelOpenChange(false);
                          navigate({
                            kind: "placeholder",
                            surface: "settings",
                            path: "/settings/source-control",
                          });
                        },
                      }),
                run: (
                  message: string,
                  includeUnstaged: boolean,
                  paths: string[] | null,
                  whole: string[],
                ) => {
                  const { action, status: pinned, forge: pinnedForge } = panelChain;
                  setPanelChain(null);
                  onPanelOpenChange(false);
                  // The quick action already asked about the default branch.
                  void runChain(action, {
                    message,
                    includeUnstaged,
                    paths,
                    whole,
                    confirmed: true,
                    pinned,
                    pinnedForge,
                  });
                },
              },
            }
          : {})}
      />
      <CreatePullRequestDialog
        summary={summary}
        status={
          prDetails && status?.index_lock
            ? { ...prDetails.status, index_lock: status.index_lock }
            : (prDetails?.status ?? null)
        }
        {...(prDetails ? { forge: prDetails.forge } : {})}
        moved={detailsMoved}
        onLookAgain={() => lookAgain(prDetails?.status ?? null)}
        open={prDetails !== null}
        onOpenChange={(open) => {
          if (!open) setPrDetails(null);
        }}
        onPushed={() => {
          notifyThreadLinks(threadId);
          void refresh(true);
        }}
      />
      <GitDefaultBranchConfirmDialog
        open={confirming !== null}
        title={possiblePush ?? t("gitButton.confirm.title", { branch: confirmBranch })}
        description={
          possiblePush
            ? t("gitButton.confirm.mayPush", { branch: confirmBranch })
            : confirmUnknownRepo
              ? t(into ? "gitButton.confirm.bodyUnknownPr" : "gitButton.confirm.bodyUnknown", {
                  branch: confirmBranch,
                  repo: `${confirmUnknownRepo.owner}/${confirmUnknownRepo.repo}`,
                  into,
                })
              : confirmRepo
                ? t(into ? "gitButton.confirm.bodyForkPr" : "gitButton.confirm.bodyFork", {
                    branch: confirmBranch,
                    repo: `${confirmRepo.owner}/${confirmRepo.repo}`,
                    into,
                  })
                : t("gitButton.confirm.body", { branch: confirmBranch })
        }
        moved={confirmMoved}
        onLookAgain={() => lookAgain(confirming?.status ?? null)}
        place={confirming ? placeText(t, confirming.status) : null}
        asked={JSON.stringify([placeKey(confirming?.status ?? null), changesKey(status)])}
        cancelLabel={t("common:cancel")}
        continueLabel={possiblePush ?? t("gitButton.confirm.continue", { branch: confirmBranch })}
        {...(confirming && branchFrom
          ? {
              newBranch: {
                suggested: confirming.status.suggested_branch ?? "",
                typed: branchName.typed.name,
                onType: (name: string) => branchName.type({ name }),
                fieldLabel: t("gitButton.confirm.newBranch"),
                actionLabel: t("gitButton.confirm.createBranch"),
                note: joinSentences([
                  commitsFiles,
                  unpushed > 0
                    ? t("gitButton.confirm.localCommits", {
                        branch: confirmBranch,
                        count: unpushed,
                      })
                    : null,
                ]),
                onCreate: (name: string) => {
                  setConfirming(null);
                  void continueOnNewBranch({ ...confirming, forge: branchFrom }, name);
                },
              },
            }
          : {})}
        onCancel={() => {
          branchName.clear();
          setConfirming(null);
        }}
        onContinue={() => {
          const pending = confirming;
          branchName.clear();
          setConfirming(null);
          if (pending) {
            void runChain(pending.action, {
              confirmed: true,
              pinned: pending.status,
              pinnedForge: pending.forge,
            });
          }
        }}
      />
    </>
  );
}
