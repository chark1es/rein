import {
  ChevronDownIcon,
  FolderPlusIcon,
  LaptopIcon,
  MessageSquareDashedIcon,
  PlusIcon,
  SquarePenIcon,
} from "lucide-react";
import { useEffect, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { ThreadRows, ThreadSections } from "@/components/inbox/ThreadSections";
import { PhoneLargeTitle } from "@/components/shell/PhoneNav";
import { LoadingState } from "@/components/ui/skeleton";
import {
  loadProjects,
  newThreadTargetOf,
  sidebarProjects,
  useProjects,
} from "@/features/projects/store";
import { useRemote } from "@/features/remote/remoteStore";
import { useThreadSettings } from "@/features/threads/settings";
import { useInboxNow } from "@/hooks/use-now";
import { monogram } from "@/lib/grouping";
import { formatNumber } from "@/lib/i18n";
import { inboxForState, needsAttention, routeThreadId, shelfRows } from "@/lib/inbox";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { getClient, navigate, openNewThread, toggleProject, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

/**
 * The phone's home with no computer to connect to (ADR-083). It is the whole
 * first run, as in T3 Code: no wizard, no error, one way forward.
 */
function NoComputer() {
  const { t } = useTranslation("sidebar");
  return (
    <section className="q-home-empty" aria-labelledby="no-computer-title">
      <span className="q-home-empty-ic" aria-hidden>
        <LaptopIcon className="q-icon s20" strokeWidth={1.5} />
      </span>
      <h2 id="no-computer-title" className="q-home-empty-title">
        {t("noComputer.title")}
      </h2>
      <p className="q-home-empty-body">{t("noComputer.body")}</p>
      <button
        type="button"
        className="q-btn primary lg q-home-empty-act"
        onClick={() => navigate(ADD_COMPUTER_ROUTE)}
      >
        <PlusIcon className="q-icon" strokeWidth={1.75} aria-hidden />
        {t("noComputer.add")}
      </button>
    </section>
  );
}

/**
 * One quiet line under the title while the connection is not up, as T3's
 * header reads "Reconnecting to {name}". It reads the client's own status;
 * the first handshake also shows skeleton rows below it.
 */
function HomeStatus() {
  const { t } = useTranslation(["sidebar", "shell"]);
  const status = useApp((state) => state.connection.status);
  const machine = useRemote((state) => state.active?.machineName ?? null);
  const host = useApp((state) =>
    state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
  );
  if (status === "online") return null;
  const name = machine ?? host;
  const key =
    status === "connecting" ? "connecting" : status === "degraded" ? "reconnecting" : "unreachable";
  return (
    <p className="q-ph-sub q-home-status" role="status">
      <span className="q-home-status-text">
        {name ? t(`homeStatus.${key}`, { name }) : t(`homeStatus.${key}Unnamed`)}
      </span>
      {status === "offline" ? (
        <button
          type="button"
          className="q-btn ghost q-inline-end q-home-status-act"
          onClick={() => getClient().reconnectNow()}
        >
          {t("shell:offline.reconnect")}
        </button>
      ) : null}
    </p>
  );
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
  const { t, i18n } = useTranslation(["sidebar", "common"]);
  const state = useApp((s) => s);
  const noComputer = state.noComputer;
  const settings = useThreadSettings();
  // Advances the moment a snooze wakes, so the thread leaves Snoozed on time.
  const now = useInboxNow(Object.values(state.threads));
  const loading = state.loadingThreads;
  const grouped = settings.groupByProject;
  const parts = useMemo(
    () =>
      inboxForState(state, now, {
        workingSection: settings.workingSection,
        groupByProject: grouped,
      }),
    [state, now, settings.workingSection, grouped],
  );
  const projects = useProjects((value) => value.projects);
  const prefs = useProjects((value) => value.prefs);
  const localHostId = state.localHostId;
  useEffect(() => {
    if (localHostId) void loadProjects();
  }, [localHostId]);
  // The Chats group's name is translated when the groups are built, so a
  // language switch builds them again.
  const language = i18n.language;
  const groups = useMemo(
    () =>
      grouped && language
        ? sidebarProjects({
            visible: parts.active,
            all: Object.values(state.threads),
            projects,
            prefs,
          })
        : [],
    [grouped, parts.active, state.threads, projects, prefs, language],
  );
  const showHost = useMemo(
    () => new Set(Object.values(state.threads).map((thread) => thread.host)).size > 1,
    [state.threads],
  );
  const allEmpty = Object.keys(state.threads).length === 0 && projects.length === 0 && !loading;
  const selectedId = state.ui.selectedThreadId;
  // Back on the Inbox nothing is open, so a closed section or folder reveals
  // nothing; the selection alone only highlights a row that already shows.
  const revealId = routeThreadId(state.ui.route, selectedId);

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
      >
        {noComputer ? null : <HomeStatus />}
      </PhoneLargeTitle>
      <div className="q-ph-body">
        {noComputer ? (
          <NoComputer />
        ) : loading && Object.keys(state.threads).length === 0 ? (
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
            hosts={state.hosts}
            selectedId={selectedId}
            revealId={revealId}
            now={now}
            showHost={showHost}
            folders={
              grouped
                ? groups.map((group) => {
                    const closed = state.ui.layout.closedProjects[group.key] === true;
                    // A closed folder still shows the open thread, as T3 keeps it.
                    const shown = shelfRows(group.threads, !closed, revealId);
                    const you = group.threads.some((thread) => needsAttention(thread, now));
                    const newThreadHere = () => openNewThread(newThreadTargetOf(group));
                    return (
                      <section
                        key={group.key}
                        aria-label={t("projects.groupLabel", {
                          name: group.name,
                          host: state.hosts[group.host]?.name ?? group.host,
                        })}
                      >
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
                          <span className="hn">{state.hosts[group.host]?.name ?? group.host}</span>
                          <span className="grow" />
                          {closed ? (
                            <>
                              {you ? (
                                <span
                                  className="q-dot you"
                                  role="img"
                                  aria-label={t("projects.needsYou")}
                                />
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
                              aria-label={t("projects.newThreadInLabel", {
                                name: group.name,
                                host: state.hosts[group.host]?.name ?? group.host,
                              })}
                              onClick={newThreadHere}
                            >
                              {t(group.hasThreads ? "projects.noActive" : "projects.empty")}
                            </button>
                          </div>
                        ) : closed && shown.length === 0 ? null : (
                          <ThreadRows
                            threads={shown}
                            hosts={state.hosts}
                            selectedId={selectedId}
                            now={now}
                            withProject={false}
                            showHost={false}
                          />
                        )}
                      </section>
                    );
                  })
                : undefined
            }
          />
        )}
        <div className="h-4" />
      </div>
    </>
  );
}
