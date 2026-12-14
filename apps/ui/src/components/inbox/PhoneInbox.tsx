import {
  ChevronDownIcon,
  FolderPlusIcon,
  MessageSquareDashedIcon,
  SquarePenIcon,
} from "lucide-react";
import { useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { MachineMark } from "@/components/common/MachineMark";
import { NoComputer } from "@/components/inbox/NoComputer";
import { ThreadRows, ThreadSections } from "@/components/inbox/ThreadSections";
import {
  actionLabel,
  ConnectionDetails,
  runConnectionAction,
} from "@/components/shell/ConnectionDetails";
import {
  connectionHeadline,
  connectionSecondary,
  savedThreadsLine,
  savedThreadsPart,
} from "@/components/shell/connectionCopy";
import { PhoneLargeTitle } from "@/components/shell/PhoneNav";
import { useConnectionProblem, useSavedAt } from "@/components/shell/useConnectionProblem";
import { LoadingState } from "@/components/ui/skeleton";
import { PhoneLoadGate } from "@/features/hostLoad/LoadGate";
import { useGroupColors, useGroupPlace } from "@/features/projects/SidebarProjects";
import {
  idleProjects,
  isFolderClosed,
  manyHostsOnOneMachine,
  type SidebarProject,
  startNewThreadIn,
  useAnyProject,
  useProjectGroups,
  useProjectListsLoading,
  useProjectNames,
} from "@/features/projects/store";
import { useInGroups } from "@/features/threads/groups";
import { useThreadSettings } from "@/features/threads/settings";
import type { HostSummary } from "@/gen";
import { useInboxInput } from "@/hooks/use-inbox-input";
import { useInboxNow } from "@/hooks/use-now";
import { problemAction } from "@/lib/client/connectionStatus";
import { monogram } from "@/lib/grouping";
import { formatNumber } from "@/lib/i18n";
import { inboxForState, needsAttention, routeThreadId, shelfRows } from "@/lib/inbox";
import { openNewThread, toggleProject, useApp } from "@/lib/store/appStore";
import { groupOf } from "@/lib/threadGroups";
import { cn } from "@/lib/utils";

/**
 * The connection while it is coming up and nothing is wrong yet (ADR-092):
 * "Connecting to {name}", as T3's header does, and when saved threads are on
 * screen, when they were saved (ADR-094). It sits in the nav bar's middle,
 * whose height is fixed, so the list does not jump up when it goes away a
 * moment later.
 */
function HomeConnecting() {
  const { t } = useTranslation(["sidebar", "shell"]);
  const { t: shell } = useTranslation("shell");
  const status = useApp((state) => state.connection.status);
  const { problem, name } = useConnectionProblem();
  const savedAt = useSavedAt();
  if (status === "online" || problem) return null;
  // The first handshake, or a blip still inside its grace second.
  const connecting =
    status === "connecting"
      ? name
        ? t("homeStatus.connecting", { name })
        : t("homeStatus.connectingUnnamed")
      : null;
  if (connecting === null && savedAt === null) return null;
  return (
    <span className="q-nav-status" role="status">
      {connecting !== null ? <span className="q-home-status-head">{connecting}</span> : null}
      {connecting !== null && savedAt !== null ? <LineBreak /> : null}
      {savedAt !== null ? (
        <span className="q-home-status-sub">
          {connecting !== null
            ? savedThreadsPart(savedAt, shell)
            : savedThreadsLine(savedAt, shell)}
        </span>
      ) : null}
    </span>
  );
}

/**
 * What is wrong once something has failed for a second (ADR-092), under the
 * title: the problem in words, the one action that helps, and a Details
 * disclosure with the steps and facts.
 */
function HomeProblem() {
  const { t } = useTranslation(["sidebar", "shell"]);
  const { t: shell } = useTranslation("shell");
  const status = useApp((state) => state.connection.status);
  const lastSyncAt = useApp((state) => state.lastSyncAt);
  const { problem, name } = useConnectionProblem();
  const savedAt = useSavedAt();
  const [open, setOpen] = useState(false);
  const detailsId = useId();
  if (status === "online" || !problem) return null;
  const secondary = connectionSecondary(problem, lastSyncAt, shell, savedAt);
  const action = problemAction(problem);
  const label = actionLabel(action, shell);
  return (
    <div className="q-ph-sub q-home-conn" data-reason={problem.reason}>
      <p className="q-home-status">
        <span className="q-home-status-text" role="status">
          <span className="q-home-status-head">{connectionHeadline(problem, name, shell)}</span>
          {secondary.length > 0 ? (
            <>
              <LineBreak />
              <span className="q-home-status-sub">{secondary.join(" · ")}</span>
            </>
          ) : null}
        </span>
      </p>
      <div className="q-home-status-acts">
        {action && label ? (
          <button
            type="button"
            className="q-btn ghost q-home-status-act"
            onClick={() => runConnectionAction(action)}
          >
            {label}
          </button>
        ) : null}
        <button
          type="button"
          className="q-btn ghost q-home-status-act q-home-status-more"
          aria-expanded={open}
          aria-controls={detailsId}
          onClick={() => setOpen((value) => !value)}
        >
          {open ? t("shell:connection.hideDetails") : t("shell:connection.details")}
        </button>
      </div>
      {open ? (
        <ConnectionDetails id={detailsId} problem={problem} name={name} className="q-ph-conn" />
      ) : null}
    </div>
  );
}

/**
 * The pause between the status line's two lines. They stack visually, so it
 * is hidden; a screen reader and a copied selection read it as a sentence
 * break instead of "atlasshowing".
 */
function LineBreak() {
  const { t } = useTranslation("shell");
  return <span className="sr-only">{t("connection.lineBreak")}</span>;
}

/**
 * Phone inbox: the same sections as the desktop sidebar (T3's Pinned,
 * Active, Working, Snoozed and Settled), folded into the narrow stacked
 * navigation. With "Group by project" on, Active threads sit in project
 * folders, built as the desktop builds them (`sidebarProjects`), so a
 * registered project keeps its folder and "New thread here" with no Active
 * thread. The desktop footer destinations live in the tab bar.
 */
export function PhoneInbox() {
  const { t } = useTranslation(["sidebar", "common"]);
  const inboxInput = useInboxInput();
  const { threads, hosts } = inboxInput;
  const noComputer = useApp((state) => state.noComputer);
  // Keyed on every computer (ADR-134): an empty computer in front never
  // hides another one's threads.
  const loading = useApp(
    (state) =>
      state.loadingThreads || Object.values(state.elsewhere).some((slice) => slice.loadingThreads),
  );
  const selectedId = useApp((state) => state.ui.selectedThreadId);
  const route = useApp((state) => state.ui.route);
  const closedProjects = useApp((state) => state.ui.layout.closedProjects);
  const settings = useThreadSettings();
  // A renamed project is named by its new name on line two and in the slot.
  const projectNames = useProjectNames();
  const all = useMemo(() => Object.values(threads), [threads]);
  // Advances the moment a snooze wakes, so the thread leaves Snoozed on time.
  const now = useInboxNow(all);
  const grouped = settings.groupByProject;
  // Thread groups (ADR-145): a grouped thread stays with its group in Active.
  const inGroups = useInGroups();
  const parts = useMemo(
    () =>
      inboxForState(inboxInput, now, {
        workingSection: settings.workingSection,
        groupByProject: grouped,
        inGroup: (thread) => groupOf(thread, inGroups) !== null,
      }),
    [inboxInput, now, settings.workingSection, grouped, inGroups],
  );
  // In the flat inbox, offer folders only until the first thread exists.
  const groups = useProjectGroups(parts.active, all, true);
  const idle = useMemo(() => (grouped ? [] : idleProjects(groups)), [grouped, groups]);
  const anyProject = useAnyProject();
  const showHost = useMemo(() => manyHostsOnOneMachine(all), [all]);
  // "No projects yet" waits for every computer's project list too.
  const projectsLoading = useProjectListsLoading();
  const allEmpty = all.length === 0 && !anyProject && !loading && !projectsLoading;
  // Back on the Inbox nothing is open, so a closed section or folder reveals
  // nothing; the selection alone only highlights a row that already shows.
  const revealId = routeThreadId(route, selectedId);

  return (
    <>
      <PhoneLargeTitle
        title={t("inbox")}
        actions={
          noComputer ? null : (
            <button
              type="button"
              className="navbtn"
              aria-label={t("newThread")}
              onClick={() => openNewThread()}
            >
              <SquarePenIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
            </button>
          )
        }
        status={noComputer ? null : <HomeConnecting />}
      >
        {noComputer ? null : <HomeProblem />}
      </PhoneLargeTitle>
      <div className="q-ph-body">
        {noComputer ? (
          <NoComputer />
        ) : (loading || (projectsLoading && !anyProject)) && all.length === 0 ? (
          <LoadingState label={t("loadingThreads")} bodyClassName="q-ph-pg">
            {[68, 52, 76, 60].map((width) => (
              <div key={width} className="q-row">
                <span className="q-row-st">
                  <span className="q-skel" style={{ width: 12, height: 12, borderRadius: "50%" }} />
                </span>
                <span className="q-row-main" style={{ gap: 8, paddingTop: 2 }}>
                  <span className="q-skel" style={{ height: 12, width: `${width}%` }} />
                  <span className="q-skel" style={{ height: 10, width: "44%" }} />
                </span>
              </div>
            ))}
          </LoadingState>
        ) : allEmpty ? (
          <div className="q-empty q-side-empty" style={{ paddingTop: 24 }}>
            <h3>{t("empty.noProjects")}</h3>
            <p>{t("empty.noProjectsBodyPhone")}</p>
            <button type="button" className="q-btn secondary" onClick={() => openNewThread()}>
              <FolderPlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("empty.addProject")}
            </button>
          </div>
        ) : (
          <ThreadSections
            variant="phone"
            parts={parts}
            hosts={hosts}
            selectedId={selectedId}
            revealId={revealId}
            now={now}
            showHost={showHost}
            projectNames={projectNames}
            folders={
              grouped
                ? groups.map((group) => (
                    <PhoneFolder
                      key={group.key}
                      group={group}
                      hosts={hosts}
                      closed={isFolderClosed(closedProjects, group)}
                      revealId={revealId}
                      selectedId={selectedId}
                      now={now}
                    />
                  ))
                : undefined
            }
            afterActive={
              all.length === 0 && idle.length > 0 ? (
                <section aria-label={t("projects.title")}>
                  {idle.map((group) => (
                    <PhoneFolder
                      key={group.key}
                      group={group}
                      hosts={hosts}
                      closed={isFolderClosed(closedProjects, group)}
                      revealId={revealId}
                      selectedId={selectedId}
                      now={now}
                    />
                  ))}
                </section>
              ) : undefined
            }
          />
        )}
        <div className="h-4" />
      </div>
      {/* Below the list, not over it: the pill's height comes out of the
          list's, so the last section stays readable and tappable (ADR-140). */}
      {noComputer ? null : <PhoneLoadGate />}
    </>
  );
}

/** One project folder on the phone, as the desktop sidebar builds it (ADR-134). */
function PhoneFolder({
  group,
  hosts,
  closed,
  revealId,
  selectedId,
  now,
}: {
  group: SidebarProject;
  hosts: Record<string, HostSummary>;
  closed: boolean;
  revealId: string | null;
  selectedId: string | null;
  now: number;
}) {
  const { t } = useTranslation("sidebar");
  const place = useGroupPlace(group, hosts);
  const colors = useGroupColors(group);
  // A closed folder still shows the open thread, as T3 keeps it.
  const shown = shelfRows(group.threads, !closed, revealId);
  const you = group.threads.some((thread) => needsAttention(thread, now));
  return (
    <section aria-label={t("projects.groupLabel", { name: group.name, host: place })}>
      <button
        type="button"
        className="q-ph-pg-h"
        aria-expanded={!closed}
        onClick={() => toggleProject(group.key)}
      >
        <span className="q-pmono" aria-hidden="true">
          {group.chat ? (
            <MessageSquareDashedIcon className="q-icon s12" strokeWidth={1.5} />
          ) : (
            monogram(group.name)
          )}
        </span>
        <span className="nm">{group.name}</span>
        {colors.length > 0 ? (
          <span className="q-pg-mcs">
            {colors.map((color) => (
              <MachineMark key={color} color={color} />
            ))}
          </span>
        ) : null}
        <span className="hn">{place}</span>
        <span className="grow" />
        {closed ? (
          <>
            {you ? (
              <span className="q-dot you" role="img" aria-label={t("projects.needsYou")} />
            ) : null}
            <span className="ct q-num">{formatNumber(group.threads.length)}</span>
          </>
        ) : null}
        <ChevronDownIcon
          className={cn("chev q-icon", closed && "closed")}
          strokeWidth={1.5}
          aria-hidden
        />
      </button>
      {!closed && group.threads.length === 0 ? (
        <div className="q-rows">
          <button
            type="button"
            className="q-pg-empty"
            aria-label={t("projects.newThreadInLabel", { name: group.name, host: place })}
            onClick={() => startNewThreadIn(group)}
          >
            {t(group.hasThreads ? "projects.noActive" : "projects.empty")}
          </button>
        </div>
      ) : closed && shown.length === 0 ? null : (
        <ThreadRows
          threads={shown}
          hosts={hosts}
          selectedId={selectedId}
          now={now}
          withProject={false}
          showHost={false}
          folderName={group.chat ? null : group.name}
        />
      )}
    </section>
  );
}
