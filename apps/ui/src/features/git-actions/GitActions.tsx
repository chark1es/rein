import {
  ChevronDownIcon,
  CloudUploadIcon,
  ExternalLinkIcon,
  GitCommitHorizontalIcon,
  GitPullRequestIcon,
  Loader2Icon,
} from "lucide-react";
import { type ReactNode, useCallback, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { CreatePullRequestDialog, GitActionsDialog } from "@/components/thread/GitActionsDialog";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { CollapsedLabelTip, Tip } from "@/components/ui/tooltip";
import { ForgeApi, forgeLabel } from "@/features/forge/store";
import { notifyThreadLinks } from "@/features/forge/threadLinks";
import type { GitThreadStatus, ThreadSummary } from "@/gen";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { getClient, navigate, pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import {
  type ChainDeps,
  type ChainDone,
  type ChainOutcome,
  type ChainPhase,
  NO_MESSAGE,
  runGitChain,
} from "./chain";
import {
  buildMenuItems,
  CHAIN_LABEL,
  type ForgeContext,
  forkBaseName,
  type GitChainAction,
  type GitMenuItem,
  isNotARepository,
  type MenuReason,
  pullRequestBase,
  pushDefaultUnknown,
  pushesToDefaultBranch,
  type QuickAction,
  type QuickLabel,
  resolveQuickAction,
} from "./logic";
import { type GitActionsApi, gitActionsApi } from "./store";
import { findOpenPullRequest, useGitRepoState } from "./useGitRepoState";

/** A chain and the status and forge answer it was decided from. */
type Pinned = { action: GitChainAction; status: GitThreadStatus; forge: ForgeContext };

/** A failure stays up long enough to read what finished and what did not. */
const FAILURE_TOAST_MS = 15_000;

const liveForgeApi = () =>
  new ForgeApi((request, options) => getClient().request(request, options));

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
 * straight to the default branch.
 *
 * `showButton` is off on the phone, where the thread menu opens the panel.
 */
export function GitActions({
  summary,
  showButton,
  panelOpen,
  onPanelOpenChange,
  git: gitOverride,
  forgeApi = liveForgeApi,
}: {
  summary: ThreadSummary;
  showButton: boolean;
  panelOpen: boolean;
  onPanelOpenChange: (open: boolean) => void;
  git?: GitActionsApi;
  forgeApi?: () => ForgeApi;
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  const git = useMemo(() => gitOverride ?? gitActionsApi(), [gitOverride]);
  const threadId = summary.thread_id;
  const repoState = useGitRepoState({
    threadId,
    activity: `${summary.last_activity}\u0000${summary.agent_state}`,
    enabled: showButton,
    git,
    forge: forgeApi,
  });
  const { status, statusError, forge, refresh } = repoState;

  const [phase, setPhase] = useState<ChainPhase | null>(null);
  const running = useRef(false);
  /** A chain waiting for "push to the default branch?", with the status it was decided from. */
  const [confirming, setConfirming] = useState<Pinned | null>(null);
  /** The chain the panel continues once the person writes a message. */
  const [panelChain, setPanelChain] = useState<Pinned | null>(null);
  const [prDetails, setPrDetails] = useState<{
    status: GitThreadStatus;
    forge: ForgeContext;
  } | null>(null);

  const deps: ChainDeps = useMemo(
    () => ({
      // The one-click chain always gets words: a model's, or plain ones from
      // the change when no model can write them (generation off, an agent
      // rein does not run for text). The toast says which.
      generateCommitMessage: (id, includeUnstaged) =>
        git.writeCommitMessage(id, includeUnstaged, null, true),
      commit: (id, message, includeUnstaged, expect) =>
        git.commit(id, message, includeUnstaged, null, expect),
      push: (id, setUpstream, expect) => git.push(id, setUpstream, expect),
      generatePullRequest: (id, base, baseRemote) =>
        git.generatePullRequest(id, base, true, baseRemote),
      findOpenPr: (repo, branch, headOwner) =>
        findOpenPullRequest(forgeApi(), repo, branch, headOwner),
      openPr: (id, repo, title, body, base, expect) =>
        forgeApi().openPr(id, repo, title, body, base, false, expect),
    }),
    [git, forgeApi],
  );

  const shown = useCallback(
    (error: string) => (error === NO_MESSAGE ? t("git.failed") : error),
    [t],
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
        pushToast({
          title: t("git.pushed", { branch: done.push.branch, upstream: done.push.upstream }),
          ...(done.commit
            ? {
                description:
                  withPlain(
                    t("git.committed", {
                      commit: done.commit.short_commit,
                      subject: done.commit.subject,
                    }),
                  ) ?? "",
              }
            : {}),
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
    ) => {
      switch (outcome.kind) {
        case "done":
          announce(outcome.done);
          return;
        case "failed": {
          const note = finishedNote(outcome.done, outcome.step === "commit" ? null : outcome.step);
          pushToast({
            title: t(`gitButton.failed.${outcome.step}`),
            // One paragraph: git's reason, then what had already finished.
            description: note ? `${sentence(shown(outcome.error))} ${note}` : shown(outcome.error),
            variant: "error",
            ttlMs: FAILURE_TOAST_MS,
          });
          return;
        }
        case "needs_message":
          // Nothing ran yet: the panel continues the same chain, from the
          // same status, once the person writes the message.
          setPanelChain({ action, status: pinned, forge: pinnedForge });
          onPanelOpenChange(true);
          return;
        case "needs_pr_details":
          announce(outcome.done);
          setPrDetails({ status: outcome.status, forge: pinnedForge });
          return;
      }
    },
    [announce, finishedNote, onPanelOpenChange, shown, t],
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
        confirmed?: boolean;
        pinned?: GitThreadStatus;
        pinnedForge?: ForgeContext;
      } = {},
    ) => {
      if (running.current) return;
      const pinned = options.pinned ?? status;
      const pinnedForge = options.pinnedForge ?? forge;
      if (!pinned) return;
      if (!options.confirmed && pushesToDefaultBranch(pinned, action, pinnedForge)) {
        setConfirming({ action, status: pinned, forge: pinnedForge });
        return;
      }
      running.current = true;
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
          },
          setPhase,
        );
        if (outcome.done.pr || outcome.done.existingPr) notifyThreadLinks(threadId);
        report(action, pinned, pinnedForge, outcome);
      } finally {
        running.current = false;
        setPhase(null);
        void refresh(true);
      }
    },
    [deps, forge, refresh, report, status, threadId],
  );

  const quick = resolveQuickAction(status, forge, statusError);
  const menuItems = buildMenuItems(status, forge, phase !== null);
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
    if (action.hint === "unavailable" && statusError) {
      return t("gitButton.hint.unavailableBecause", { error: shown(statusError) });
    }
    return t(`gitButton.hint.${action.hint}`);
  };

  const onQuick = () => {
    if (phase !== null) return;
    if (quick.kind === "run") void runChain(quick.action);
    else if (quick.kind === "view_pr") void openExternalUrl(quick.url);
  };

  const onMenuItem = (item: GitMenuItem) => {
    if (item.disabledReason) return;
    switch (item.id) {
      case "commit":
        setPanelChain(null);
        onPanelOpenChange(true);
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

  const button = showButton ? (
    <fieldset
      className={cn("q-git-split", phase !== null && "busy")}
      aria-label={t("gitButton.group")}
    >
      {phase !== null ? (
        <button type="button" className="q-btn q-git-part main" disabled aria-live="polite">
          <Loader2Icon className="q-icon s14 animate-spin" strokeWidth={1.5} aria-hidden />
          <span className="q-clabel">{t(`gitButton.phase.${phase}`)}</span>
        </button>
      ) : quick.kind === "hint" ? (
        <Tip label={hintText(quick)} type="description">
          <button type="button" className="q-btn q-git-part main off" aria-disabled="true">
            {quickIcon(quick.label)}
            <span className="q-clabel">{actionText(quick.label)}</span>
          </button>
        </Tip>
      ) : (
        <CollapsedLabelTip label={actionText(quick.label)}>
          <button type="button" className="q-btn q-git-part main" onClick={onQuick}>
            {quickIcon(quick.label)}
            <span className="q-clabel">{actionText(quick.label)}</span>
          </button>
        </CollapsedLabelTip>
      )}
      <Menu
        onOpenChange={(open) => {
          // The menu is where a person looks for the PR: ask the forge again.
          if (open) void refresh(true);
        }}
      >
        <MenuTrigger
          className="q-btn q-git-part menu"
          aria-label={t("gitButton.options")}
          disabled={phase !== null}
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
                ) : item.id === "push" ? (
                  <CloudUploadIcon />
                ) : item.id === "view_pr" ? (
                  <ExternalLinkIcon />
                ) : (
                  <GitPullRequestIcon />
                )
              }
              disabled={item.disabledReason !== null}
              {...(item.disabledReason ? { description: reasonText(item.disabledReason) } : {})}
              onSelect={() => onMenuItem(item)}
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
  const confirmRepo =
    confirming && forkBaseName(confirming.forge) ? (confirmTarget?.repo ?? null) : null;
  // The push repository's default is not known yet (split fetch and push
  // URLs, forge still loading or failed): say so instead of claiming it.
  const confirmUnknownRepo =
    confirming && confirmTarget && pushDefaultUnknown(confirmTarget, confirming.forge)
      ? (confirmTarget.repo ?? null)
      : null;

  if (!status && isNotARepository(statusError)) return null;

  return (
    <>
      {button}
      <GitActionsDialog
        summary={summary}
        open={panelOpen}
        onOpenChange={(open) => {
          if (!open) {
            setPanelChain(null);
            // A commit or push made in the panel changes what the button offers.
            if (showButton) void refresh(true);
          }
          onPanelOpenChange(open);
        }}
        {...(panelChain
          ? {
              chain: {
                label: actionText(CHAIN_LABEL[panelChain.action], panelChain.forge),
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
                run: (message: string, includeUnstaged: boolean) => {
                  const { action, status: pinned, forge: pinnedForge } = panelChain;
                  setPanelChain(null);
                  onPanelOpenChange(false);
                  // The quick action already asked about the default branch.
                  void runChain(action, {
                    message,
                    includeUnstaged,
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
        status={prDetails?.status ?? null}
        {...(prDetails ? { forge: prDetails.forge } : {})}
        open={prDetails !== null}
        onOpenChange={(open) => {
          if (!open) setPrDetails(null);
        }}
        onPushed={() => {
          notifyThreadLinks(threadId);
          void refresh(true);
        }}
      />
      <Dialog open={confirming !== null} onOpenChange={(open) => !open && setConfirming(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("gitButton.confirm.title", { branch: confirmBranch })}</DialogTitle>
            <DialogDescription>
              {confirmUnknownRepo
                ? t("gitButton.confirm.bodyUnknown", {
                    branch: confirmBranch,
                    repo: `${confirmUnknownRepo.owner}/${confirmUnknownRepo.repo}`,
                  })
                : confirmRepo
                  ? t("gitButton.confirm.bodyFork", {
                      branch: confirmBranch,
                      repo: `${confirmRepo.owner}/${confirmRepo.repo}`,
                    })
                  : t("gitButton.confirm.body", { branch: confirmBranch })}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="ghost" onClick={() => setConfirming(null)}>
              {t("common:cancel")}
            </Button>
            <Button
              onClick={() => {
                const pending = confirming;
                setConfirming(null);
                if (pending) {
                  void runChain(pending.action, {
                    confirmed: true,
                    pinned: pending.status,
                    pinnedForge: pending.forge,
                  });
                }
              }}
            >
              {t("gitButton.confirm.continue", { branch: confirmBranch })}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
