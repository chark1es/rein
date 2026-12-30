import "./projectConfig.css";

import {
  BugIcon,
  FlaskConicalIcon,
  GitBranchIcon,
  HammerIcon,
  ListChecksIcon,
  type LucideIcon,
  PlayIcon,
  Settings2Icon,
  TriangleAlertIcon,
} from "lucide-react";
import { useEffect, useState } from "react";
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
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import type { ProjectActionIcon, ProjectConfigView, ProjectConfigWarning } from "@/gen";
import { usePress } from "@/hooks/use-press";
import type { ReinClient } from "@/lib/client/client";
import { tildePath } from "@/lib/format";
import { i18n } from "@/lib/i18n";
import { getClient, useApp } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";
import { runProjectAction } from "./ProjectActionsItems";
import {
  closeReview,
  configKey,
  failure,
  getProjectConfigState,
  loadProjectConfig,
  putView,
  revokeProjectConfig,
  useProjectConfig,
  useProjectConfigState,
  worktreeCommandsPending,
} from "./store";

/**
 * Approves exactly the content `view` shows. A file that changed since is
 * refused by the daemon, and the review shows the new content instead. `computer` is
 * the one that showed it: another can answer at the same address by now.
 */
export async function approveProjectConfig(
  view: ProjectConfigView,
  client: ReinClient = getClient(),
  computer = client.computer,
): Promise<boolean> {
  if (!view.hash) return false;
  try {
    const reply = await client.request(
      {
        type: "set_project_config_trust",
        host: view.host,
        path: view.path,
        hash: view.hash,
        // The review listed them, so the approval covers them (ADR-280).
        ...(view.config?.worktree_create || view.config?.worktree_remove
          ? { worktree_commands: true }
          : {}),
      },
      { computer },
    );
    putView(reply.view, client);
    return true;
  } catch (error) {
    failure(error);
    void loadProjectConfig(view.host, view.path, client);
    return false;
  }
}

const ICONS: Record<ProjectActionIcon, LucideIcon> = {
  play: PlayIcon,
  test: FlaskConicalIcon,
  lint: ListChecksIcon,
  configure: Settings2Icon,
  build: HammerIcon,
  debug: BugIcon,
};

function Ignored({ warnings }: { warnings: ProjectConfigWarning[] }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  if (warnings.length === 0) return null;
  return (
    <div>
      <p className="q-pc-note">{t("projectActions.reviewDialog.ignored")}</p>
      <ul className="q-pc-ignored">
        {warnings.map((warning) => (
          <li key={`${warning.kind}:${warning.path}`}>
            <code>{warning.path}</code> · {t(`projectActions.warning.${warning.kind}`)}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** The file's own commands for making and removing worktrees (ADR-280). */
function WorktreeCommands({ view }: { view: ProjectConfigView }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const commands = [
    {
      key: "create",
      command: view.config?.worktree_create,
      name: t("projectActions.worktree.create"),
      when: t("projectActions.worktree.createWhen"),
    },
    {
      key: "remove",
      command: view.config?.worktree_remove,
      name: t("projectActions.worktree.remove"),
      when: t("projectActions.worktree.removeWhen"),
    },
  ].filter((entry) => entry.command);
  if (commands.length === 0) return null;
  return (
    <ul className="q-pc-actions" aria-label={t("projectActions.worktree.commands")}>
      {commands.map((entry) => (
        <li key={entry.key} className="q-pc-action">
          <GitBranchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <div className="q-pc-action-body">
            <span className="q-pc-action-name">{entry.name}</span>
            <pre className="q-pc-command">{entry.command}</pre>
            <ul className="q-pc-flags">
              <li>{entry.when}</li>
            </ul>
          </div>
        </li>
      ))}
    </ul>
  );
}

/** Every command the file can run, exactly as it will run. */
export function ProjectConfigCommands({ view }: { view: ProjectConfigView }) {
  return (
    <>
      <WorktreeCommands view={view} />
      <ActionCommands view={view} />
    </>
  );
}

function ActionCommands({ view }: { view: ProjectConfigView }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const actions = view.config?.actions ?? [];
  if (actions.length === 0) return <p className="q-pc-note">{t("projectActions.none")}</p>;
  return (
    <ul className="q-pc-actions" aria-label={t("projectActions.reviewDialog.commands")}>
      {actions.map((action) => {
        const Icon = ICONS[action.icon];
        const flags = [
          action.run_on_worktree_create ? t("projectActions.flags.worktreeCreate") : null,
          action.run_on_worktree_create && action.blocks_first_turn
            ? t("projectActions.flags.blocksFirstTurn")
            : null,
          action.run_on_settle ? t("projectActions.flags.settle") : null,
          action.stop_on_settle ? t("projectActions.flags.stopOnSettle") : null,
          action.preview_url
            ? t(
                action.auto_open_preview
                  ? "projectActions.flags.opensPreview"
                  : "projectActions.flags.preview",
                { url: action.preview_url },
              )
            : null,
        ].filter((flag): flag is string => flag !== null);
        return (
          <li key={action.name} className="q-pc-action">
            <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <div className="q-pc-action-body">
              <span className="q-pc-action-name">{action.name}</span>
              <pre className="q-pc-command">{action.command}</pre>
              {flags.length > 0 ? (
                <ul className="q-pc-flags">
                  {flags.map((flag) => (
                    <li key={flag}>{flag}</li>
                  ))}
                </ul>
              ) : null}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

/**
 * The review of a folder's `rein.json` before any of its commands may run on
 * that computer. Approval names the exact content shown here: if the file
 * changes, the daemon refuses it and asks again.
 */
export function ProjectConfigReviewDialog() {
  const { t } = useTranslation(["thread", "threadShell", "common"]);
  const reviewing = useProjectConfigState((state) => state.reviewing);
  const entry = useProjectConfig(
    reviewing?.host ?? null,
    reviewing?.path ?? null,
    null,
    reviewing?.client ?? null,
  );
  // Settings names the computer it approves through; a thread's review is that of the
  // computer in front as it opened, whose host table named it then.
  const frontHostName = useApp((state) =>
    reviewing ? (state.hosts[reviewing.host]?.name ?? reviewing.host) : "",
  );
  const [named, setNamed] = useState({ reviewing, name: frontHostName });
  if (named.reviewing !== reviewing) setNamed({ reviewing, name: frontHostName });
  const hostName = reviewing?.computer ?? named.name;
  const [busy, setBusy] = useState(false);
  const open = reviewing !== null;

  // Always show what is on disk now, not what an earlier read saw.
  useEffect(() => {
    if (reviewing) void loadProjectConfig(reviewing.host, reviewing.path, reviewing.client);
  }, [reviewing]);

  // Another computer answers there now: what was read is not about that one.
  const isElsewhere = reviewing !== null && reviewing.client.computer !== reviewing.reached;
  useEffect(() => {
    if (!isElsewhere) return;
    closeReview();
    pushToast({ variant: "error", title: i18n.t("shell:capture.computerChanged") });
  }, [isElsewhere]);

  const view = entry?.view ?? null;
  const loading = !view && (entry?.loading ?? true);
  const runAfter = reviewing?.runAfter
    ? view?.config?.actions.find((action) => action.name === reviewing.runAfter)
    : undefined;
  const approveLabel = runAfter
    ? t("projectActions.reviewDialog.approveAndRun", { name: runAfter.name })
    : t("projectActions.reviewDialog.approve");

  const press = usePress();
  /**
   * What a press is a yes to: this content on this computer, and the command that
   * runs right after. The file is read again while the review is open, and a
   * command can change under its name (ADR-322).
   */
  const about = (what: "approve" | "revoke") =>
    JSON.stringify([
      [what, hostName, view?.host, view?.path, view?.hash],
      [reviewing?.threadId, runAfter?.name, runAfter?.command],
    ]);

  /** Closes this review once its answer is here. False when Cancel did, or it is another by now. */
  const closeThis = () => {
    const isOpen = getProjectConfigState().reviewing === reviewing;
    if (isOpen) closeReview();
    return isOpen;
  };

  const approve = async () => {
    if (!view || !reviewing) return;
    setBusy(true);
    const approved = await approveProjectConfig(view, reviewing.client, reviewing.reached);
    setBusy(false);
    // Cancelled meanwhile, the approval stands and nothing is run.
    if (!approved || !closeThis()) return;
    const fresh =
      getProjectConfigState().entries[configKey(view.host, view.path, reviewing.client)]?.view;
    if (runAfter && reviewing.threadId && fresh) {
      const { threadId, client, reached } = reviewing;
      void runProjectAction(threadId, fresh, runAfter, client, reached);
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) closeReview();
      }}
    >
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>{t("threadShell:projectActions.reviewDialog.title")}</DialogTitle>
          <DialogDescription>
            {t("projectActions.reviewDialog.description", { computer: hostName })}
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {loading ? (
            <LoadingState label={t("projectActions.reviewDialog.loading")}>
              <SkeletonFields rows={3} />
            </LoadingState>
          ) : !view ? (
            <p className="q-pc-note" role="status">
              {entry?.error?.message ?? t("projectActions.reviewDialog.gone")}
            </p>
          ) : (
            <>
              <p className="q-pc-path">
                <span className="q-mono">{tildePath(view.config_path)}</span>
                {view.hash ? (
                  <span className="q-pc-hash">
                    {" · "}
                    {t("projectActions.reviewDialog.content", { hash: view.hash.slice(0, 12) })}
                  </span>
                ) : null}
              </p>
              {view.trust === "changed" ? (
                <div className="q-pc-warning" role="note">
                  <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  <span>{t("projectActions.reviewDialog.changed")}</span>
                </div>
              ) : null}
              {view.error ? (
                <div className="q-pc-warning" role="note">
                  <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  <span>{t("projectActions.reviewDialog.unreadable", { error: view.error })}</span>
                </div>
              ) : !view.present ? (
                <p className="q-pc-note">{t("projectActions.reviewDialog.gone")}</p>
              ) : (
                <>
                  {view.trust === "trusted" && worktreeCommandsPending(view) ? (
                    <div className="q-pc-warning" role="note">
                      <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      <span>{t("projectActions.worktree.pending")}</span>
                    </div>
                  ) : null}
                  <ProjectConfigCommands view={view} />
                  <Ignored warnings={view.warnings} />
                  <p className="q-pc-note">{t("projectActions.reviewDialog.scope")}</p>
                </>
              )}
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={closeReview}>
            {t("common:cancel")}
          </Button>
          {view?.trust === "trusted" && !worktreeCommandsPending(view) ? (
            <Button
              key="revoke"
              variant="secondary"
              disabled={busy}
              {...press.button(about("revoke"), {
                onClick: () =>
                  void revokeProjectConfig(view, reviewing?.client, reviewing?.reached).then(
                    closeThis,
                  ),
              })}
            >
              {t("projectActions.reviewDialog.revoke")}
            </Button>
          ) : (
            <Button
              key="approve"
              disabled={busy || !view?.hash || !!view.error || !view.present}
              {...press.button(about("approve"), { onClick: () => void approve() })}
            >
              {approveLabel}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
