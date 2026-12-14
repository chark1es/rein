import {
  BugIcon,
  CircleAlertIcon,
  CircleCheckIcon,
  CircleDashedIcon,
  CircleStopIcon,
  FlaskConicalIcon,
  HammerIcon,
  ListChecksIcon,
  type LucideIcon,
  PlayIcon,
  Settings2Icon,
  ShieldAlertIcon,
} from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";

import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuNote,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import type {
  ProjectAction,
  ProjectActionIcon,
  ProjectActionRun,
  ProjectConfigView,
  ThreadSummary,
} from "@/gen";
import {
  failureTitle,
  loadProjectConfig,
  loadThreadRuns,
  openReview,
  runFailed,
  runProjectAction,
  showRunOutput,
  useProjectConfig,
  useThreadRuns,
} from "./store";

const ICONS: Record<ProjectActionIcon, LucideIcon> = {
  play: PlayIcon,
  test: FlaskConicalIcon,
  lint: ListChecksIcon,
  configure: Settings2Icon,
  build: HammerIcon,
  debug: BugIcon,
};

/** Runs shown under the actions, newest first. */
const RECENT_RUNS = 3;

/**
 * The thread's `rein.json`, when its folder has one worth a menu. Read again
 * each time the thread becomes the one shown, so a file added or changed
 * since appears without a restart.
 */
export function useThreadProjectConfig(summary: ThreadSummary): ProjectConfigView | null {
  const entry = useProjectConfig(
    summary.chat ? null : summary.host,
    summary.workspace_path,
    summary.thread_id,
  );
  const view = entry?.view ?? null;
  return view?.present ? view : null;
}

function RunStatus({ run }: { run: ProjectActionRun }) {
  const { t } = useTranslation("thread");
  if (run.skipped === "stopped") return <>{t("projectActions.run.stopped")}</>;
  if (runFailed(run)) return <>{failureTitle(run)}</>;
  if (run.exit) return <>{t("projectActions.run.finished")}</>;
  return <>{t("projectActions.run.running")}</>;
}

function runIcon(run: ProjectActionRun) {
  if (runFailed(run)) return <CircleAlertIcon className="q-danger" />;
  if (run.skipped === "stopped") return <CircleStopIcon />;
  if (run.exit) return <CircleCheckIcon />;
  return <CircleDashedIcon />;
}

/**
 * The menu's rows: the review when the file is not approved here, one row
 * per action (its command underneath), and the thread's latest runs. Shared
 * by the desktop button and the phone's thread menu.
 */
export function ProjectActionsItems({
  summary,
  view,
  label,
}: {
  summary: ThreadSummary;
  view: ProjectConfigView;
  label?: boolean;
}) {
  const { t } = useTranslation("thread");
  const runs = useThreadRuns(summary.thread_id).slice(0, RECENT_RUNS);
  const actions: ProjectAction[] = view.config?.actions ?? [];
  const review = () => openReview({ host: view.host, path: view.path }, summary.thread_id);
  return (
    <>
      <MenuGroup>
        {label ? <MenuGroupLabel>{t("projectActions.title")}</MenuGroupLabel> : null}
        {view.error ? (
          <MenuNote>{t("projectActions.unreadable")}</MenuNote>
        ) : view.trust !== "trusted" ? (
          <MenuItem
            icon={<ShieldAlertIcon />}
            description={
              view.trust === "changed"
                ? t("projectActions.trust.changed")
                : t("projectActions.trust.untrusted")
            }
            onSelect={review}
          >
            {t("projectActions.reviewEllipsis")}
          </MenuItem>
        ) : null}
        {actions.map((action) => {
          const Icon = ICONS[action.icon];
          return (
            <MenuItem
              key={action.name}
              icon={<Icon />}
              description={<span className="q-mono">{action.command}</span>}
              onSelect={() => void runProjectAction(summary.thread_id, view, action)}
            >
              {action.name}
            </MenuItem>
          );
        })}
        {!view.error && actions.length === 0 ? (
          <MenuNote>{t("projectActions.none")}</MenuNote>
        ) : null}
      </MenuGroup>
      {runs.length > 0 ? (
        <>
          <MenuSeparator />
          <MenuGroup>
            <MenuGroupLabel>{t("projectActions.recent")}</MenuGroupLabel>
            {runs.map((run) =>
              run.skipped === "untrusted" ? (
                <MenuItem
                  key={run.run_id}
                  icon={runIcon(run)}
                  description={<RunStatus run={run} />}
                  onSelect={review}
                >
                  {run.action}
                </MenuItem>
              ) : (
                <MenuItem
                  key={run.run_id}
                  icon={runIcon(run)}
                  description={<RunStatus run={run} />}
                  disabled={!run.terminal_id}
                  onSelect={() => showRunOutput(run)}
                >
                  {run.action}
                </MenuItem>
              ),
            )}
          </MenuGroup>
        </>
      ) : null}
    </>
  );
}

/**
 * The thread header's project actions (T3 Code's actions menu): shown only
 * when the thread's folder has a `rein.json`. Each action runs in a new
 * terminal in the thread's workspace.
 */
export function ProjectActionsMenu({ summary }: { summary: ThreadSummary }) {
  const { t } = useTranslation("thread");
  const view = useThreadProjectConfig(summary);
  if (!view) return null;
  return (
    <Menu
      onOpenChange={(open) => {
        if (!open) return;
        // The file may have changed on disk, and runs may have ended while
        // this device was away.
        void loadProjectConfig(view.host, view.path);
        void loadThreadRuns(summary.host, summary.thread_id);
      }}
    >
      <Tip label={t("projectActions.title")}>
        <MenuTrigger className="q-ibtn" aria-label={t("projectActions.title")}>
          <PlayIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
      </Tip>
      <MenuContent align="end" className="w-72 max-w-[calc(100vw-32px)]">
        <ProjectActionsItems summary={summary} view={view} />
      </MenuContent>
    </Menu>
  );
}

/**
 * The top of the phone's thread menu: the same rows, under a label, inline.
 * It mounts each time the menu opens, so opening the menu reads the file and
 * the runs again (a file added since shows its actions).
 */
export function ProjectActionsSection({ summary }: { summary: ThreadSummary }) {
  const view = useThreadProjectConfig(summary);
  const present = view !== null;
  useEffect(() => {
    if (!summary.chat) void loadProjectConfig(summary.host, summary.workspace_path);
  }, [summary.chat, summary.host, summary.workspace_path]);
  useEffect(() => {
    if (present) void loadThreadRuns(summary.host, summary.thread_id);
  }, [present, summary.host, summary.thread_id]);
  if (!view) return null;
  return (
    <>
      <ProjectActionsItems summary={summary} view={view} label />
      <MenuSeparator />
    </>
  );
}
