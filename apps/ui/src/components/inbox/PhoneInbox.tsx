import {
  ChevronDownIcon,
  FolderPlusIcon,
  MessageSquareDashedIcon,
  SquarePenIcon,
} from "lucide-react";
import { useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import { MachineMark } from "@/components/common/MachineMark";
import { NoComputer } from "@/components/inbox/NoComputer";
import { SavedDrafts } from "@/components/inbox/SavedDrafts";
import { ThreadRows, ThreadSections } from "@/components/inbox/ThreadSections";
import { HiddenComputers } from "@/components/shell/HiddenComputers";
import { PhoneLargeTitle } from "@/components/shell/PhoneNav";
import { UnreadableDialogHost, UnreadableInGap } from "@/components/shell/UnreadableThreads";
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
import { useSelectMode } from "@/features/threads/selection";
import { useThreadSettings } from "@/features/threads/settings";
import type { HostSummary } from "@/gen";
import { useInboxInput } from "@/hooks/use-inbox-input";
import { useKeptScroll } from "@/hooks/use-kept-scroll";
import { useInboxNow } from "@/hooks/use-now";
import { monogram } from "@/lib/grouping";
import { formatNumber } from "@/lib/i18n";
import { inboxForState, needsAttention, routeThreadId, shelfRows } from "@/lib/inbox";
import { usePhoneDrawn } from "@/lib/platform/phoneDrawn";
import { openNewThread, toggleProject, useApp } from "@/lib/store/appStore";
import { groupOf } from "@/lib/threadGroups";
import { cn } from "@/lib/utils";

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
  const isWaiting = (loading || projectsLoading) && !anyProject && all.length === 0;
  usePhoneDrawn(noComputer || all.length > 0 || anyProject || allEmpty);
  // Back on the Inbox nothing is open, so a closed section or folder reveals
  // nothing; the selection alone only highlights a row that already shows.
  const revealId = routeThreadId(route, selectedId);

  // A thread takes the inbox's place on a phone; Back lands where it was left.
  const list = useRef<HTMLDivElement | null>(null);
  useKeptScroll(list, "inbox", "data-thread-id");

  return (
    <>
      <PhoneLargeTitle title={t("inbox")} actions={noComputer ? null : <PhoneLoadGate />} />
      <div className="q-ph-fab-room">
        <div ref={list} className="q-ph-body">
          {noComputer ? null : <SavedDrafts projectNames={projectNames} />}
          {noComputer ? (
            <NoComputer />
          ) : isWaiting ? (
            <LoadingState label={t("loadingThreads")} bodyClassName="q-ph-pg">
              {[68, 52, 76, 60].map((width) => (
                <div key={width} className="q-row">
                  <span className="q-row-st">
                    <span
                      className="q-skel"
                      style={{ width: 12, height: 12, borderRadius: "50%" }}
                    />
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
          <HiddenComputers />
          <div className={noComputer ? "h-4" : "q-ph-fab-gap"}>
            <UnreadableInGap isListed={!isWaiting} />
          </div>
        </div>
        <UnreadableDialogHost />
        {noComputer ? null : <NewThreadFab />}
      </div>
    </>
  );
}

/**
 * New thread, floating at the bottom right within a thumb's reach. After the
 * list in the page's order, so a screen reader meets it before the tab bar.
 * Select mode (ADR-146) is about the threads already there: it steps aside.
 */
function NewThreadFab() {
  const { t } = useTranslation("sidebar");
  if (useSelectMode()) return null;
  return (
    <button
      type="button"
      className="q-ph-fab"
      aria-label={t("newThread")}
      onClick={() => openNewThread()}
    >
      <SquarePenIcon className="q-icon s24" strokeWidth={1.5} aria-hidden />
    </button>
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
