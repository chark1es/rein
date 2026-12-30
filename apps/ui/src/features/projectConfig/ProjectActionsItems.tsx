/**
 * The actions menu's rows (ADR-147): the review when the file is not
 * approved here, one row per action, and the thread's latest runs. They load
 * the first time a thread with a `rein.json` shows, not at startup.
 */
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

import { MenuGroup, MenuGroupLabel, MenuItem, MenuNote, MenuSeparator } from "@/components/ui/menu";
import type {
  ProjectAction,
  ProjectActionIcon,
  ProjectActionRun,
  ProjectConfigView,
  ThreadSummary,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";
import { failureTitle, showRunOutput } from "./notices";
import { openRunPreview } from "./runPreview";
import {
  configKey,
  failure,
  getProjectConfigState,
  loadProjectConfig,
  openReview,
  putRun,
  reconcileRuns,
  runFailed,
  runsMark,
  useProjectConfigState,
  worktreeCommandsPending,
} from "./store";

/** This thread's runs on the computer in front, newest first. */
export function useThreadRuns(threadId: string): ProjectActionRun[] {
  const client = getClient();
  const runs = useProjectConfigState((current) => current.runs);
  return Object.values(runs)
    .filter((run) => run.client === client && run.thread_id === threadId)
    .sort((left, right) => right.started_at.localeCompare(left.started_at));
}

/**
 * Reads the thread's recent runs again: a reconnect lost their frames, and a
 * daemon that restarted no longer has the runs this view remembers.
 */
export async function loadThreadRuns(host: string, threadId: string): Promise<void> {
  const client = getClient();
  if (!client.projectConfig) return;
  const mark = runsMark();
  try {
    const reply = await client.request({
      type: "list_project_action_runs",
      host,
      thread_id: threadId,
    });
    reconcileRuns(client, threadId, reply.runs, mark);
  } catch {
    // The menu still lists the actions; the runs just stay as they were.
  }
}

/**
 * Runs `action` from the file `view` shows, in a new terminal in the thread's
 * workspace, and shows that terminal. An unapproved file opens the review
 * first and runs the action once it is approved. All of it is on the computer that
 * `client` leads to, whichever is in front by then, and on no other that answers there.
 */
export async function runProjectAction(
  threadId: string,
  view: ProjectConfigView,
  action: ProjectAction,
  client: ReinClient = getClient(),
  computer = client.computer,
): Promise<void> {
  const file = { host: view.host, path: view.path, client };
  if (view.trust !== "trusted" || !view.hash) {
    openReview({ ...file, runAfter: action.name }, threadId);
    return;
  }
  try {
    const reply = await client.request(
      {
        type: "run_project_action",
        host: view.host,
        path: view.path,
        thread_id: threadId,
        action: action.name,
        hash: view.hash,
        cols: 100,
        rows: 30,
      },
      { computer },
    );
    putRun(reply.run, client);
    // Nobody is taken back to a computer they left meanwhile.
    if (client === getClient()) showRunOutput(reply.run);
    openRunPreview(reply.run, client);
  } catch (error) {
    const proto = toProtoError(error);
    // The file may have changed or its approval been withdrawn: read it again
    // and show the review only when that is what happened. A refusal for
    // anything else (a pairing without terminal access) keeps its own words.
    if (proto.code === "conflict" || proto.code === "forbidden") {
      await loadProjectConfig(view.host, view.path, client);
      const fresh = getProjectConfigState().entries[configKey(view.host, view.path, client)];
      const now = fresh?.client === client ? fresh.view : null;
      if (now && (now.hash !== view.hash || now.trust !== view.trust)) {
        openReview({ ...file, runAfter: action.name }, threadId);
        return;
      }
    }
    failure(error);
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

/** Runs shown under the actions, newest first. */
const RECENT_RUNS = 3;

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
  // The rows mount each time the menu opens: runs may have ended, or their
  // terminals gone, while this device was away.
  useEffect(() => {
    void loadThreadRuns(summary.host, summary.thread_id);
  }, [summary.host, summary.thread_id]);
  const actions: ProjectAction[] = view.config?.actions ?? [];
  const review = () => openReview({ host: view.host, path: view.path }, summary.thread_id);
  return (
    <>
      <MenuGroup>
        {label ? <MenuGroupLabel>{t("projectActions.title")}</MenuGroupLabel> : null}
        {view.error ? (
          <MenuNote>{t("projectActions.unreadable")}</MenuNote>
        ) : view.trust !== "trusted" || worktreeCommandsPending(view) ? (
          <MenuItem
            icon={<ShieldAlertIcon />}
            description={
              view.trust === "changed"
                ? t("projectActions.trust.changed")
                : view.trust === "trusted"
                  ? t("projectActions.trust.worktreeCommands")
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
