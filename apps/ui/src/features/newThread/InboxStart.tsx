import { useEffect, useMemo } from "react";
import { Trans, useTranslation } from "react-i18next";

import { preloadPanes } from "@/components/shell/lazyPanes";
import { useProjects } from "@/features/projects/store";
import type { HostId, Project } from "@/gen";
import { hostEnabled } from "@/lib/host-switch";
import { newThreadHost } from "@/lib/keptHost";
import { goUp } from "@/lib/platform/goBack";
import { type NewThreadTarget, navigate, openNewThread, useApp } from "@/lib/store/appStore";
import { defaultThreadHostId } from "@/lib/thread-hosts";
import { type HomeTarget, readHomeTarget } from "./prefs";

/** A path with one separator style and no trailing separators, for comparison. */
function folderKey(path: string): string {
  return path.trim().replace(/\\/g, "/").replace(/\/+$/, "");
}

/** How far the project list got: still loading, listed, or the request failed. */
export type ProjectsStatus = "loading" | "loaded" | "failed";

/**
 * Where the start screen's draft opens: the project this device last drafted
 * in, while it is still a registered project on the host, else a chat with
 * no project. `null` while the project list it needs is still loading. When
 * the list could not be read, a project that is known to be this computer's is
 * trusted rather than forgotten (the daemon still checks the folder when the
 * thread starts). A bare host name an older build saved proves nothing then.
 */
export function homeDraftTarget(
  saved: HomeTarget | null,
  host: HostId,
  projects: readonly Project[],
  status: ProjectsStatus,
): NewThreadTarget | null {
  if (saved && "workspace" in saved) {
    // A project saved on another daemon's host is not this one's, even at the
    // same path, nor one on another computer whose host has the same name. An
    // older build saved the name alone.
    const isHere = saved.host === host || saved.host === newThreadHost(host);
    if (saved.host !== undefined && !isHere) return { host, chat: true, auto: true };
    if (status === "loading") return null;
    if (status === "failed") {
      return saved.host === newThreadHost(host)
        ? { host, workspace: saved.workspace, auto: true }
        : { host, chat: true, auto: true };
    }
    const project = projects.find(
      (candidate) =>
        candidate.host === host && folderKey(candidate.path) === folderKey(saved.workspace),
    );
    if (project) return { host, workspace: project.path, auto: true };
  }
  return { host, chat: true, auto: true };
}

/**
 * The empty main view is T3 Code's home draft: with a host to start on, it
 * opens the new-thread draft straight away (on the last project drafted in,
 * or a chat), so the view reads "What should we work on?" over a composer.
 * Until a host is online it shows that question with the way to pair one.
 */
export function InboxStart() {
  const { t } = useTranslation("shell");
  const hosts = useApp((state) => state.hosts);
  const localHostId = useApp((state) => state.localHostId);
  const drafting = useApp((state) => state.ui.newThreadOpen);
  const choosing = useApp((state) => state.ui.newThreadChooserOpen);
  const paletteOpen = useApp((state) => state.ui.paletteOpen);
  // Only the start screen itself opens a draft; an unknown address that
  // falls back to this view does not.
  const isHome = useApp((state) => state.ui.route.kind === "inbox");
  const projects = useProjects((state) => state.projects);
  const projectsLoaded = useProjects((state) => state.loaded);
  const projectsFailed = useProjects((state) => state.failed === true);
  const listedHost = useProjects((state) => state.listedHost ?? null);

  // New threads start on this daemon's own host for now, as the chooser and
  // the draft enforce; a host switched off in Connect offers nothing.
  const startHosts = useMemo(
    () =>
      Object.values(hosts)
        .filter((host) => host.online && hostEnabled(host))
        .filter((host) => localHostId === null || host.host_id === localHostId),
    [hosts, localHostId],
  );
  const startHost = defaultThreadHostId(startHosts, localHostId);

  // A list read for another daemon's host says nothing about this one.
  const projectsStatus: ProjectsStatus =
    !projectsLoaded || listedHost !== startHost ? "loading" : projectsFailed ? "failed" : "loaded";
  const target = startHost
    ? homeDraftTarget(readHomeTarget(), startHost, projects, projectsStatus)
    : null;
  const targetKey = target ? JSON.stringify(target) : "";

  // Start fetching the draft view while hosts/projects load so switching into
  // the home draft is seamless.
  useEffect(() => {
    if (import.meta.env.MODE === "test") return;
    if (isHome) void preloadPanes.newThread().catch(() => undefined);
  }, [isHome]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `targetKey` is `target` by value.
  useEffect(() => {
    // The chooser, once open, decides where the draft goes; the palette
    // keeps the screen as it is until it closes.
    if (!isHome || !target || drafting || choosing || paletteOpen) return;
    openNewThread(target);
  }, [isHome, targetKey, drafting, choosing, paletteOpen]);

  return (
    <main className="q-main">
      <div className="q-center-empty">
        {isHome && startHost && target !== null ? null : (
          <section
            className="flex flex-col items-center gap-3 pb-[12vh] text-center"
            aria-labelledby="inbox-start-title"
          >
            <h2
              id="inbox-start-title"
              // The draft heading's type (T3 Code's): 24 px, 30 px from 640 px, regular.
              className="q-hero-title text-balance"
            >
              {t("start.chatTitle")}
            </h2>
            {startHost ? (
              isHome ? null : (
                // An address this app does not know lands here: offer the way back.
                <button
                  type="button"
                  className="q-hero-pick"
                  onClick={() => goUp({ kind: "inbox" })}
                >
                  {t("start.goHome")}
                </button>
              )
            ) : (
              <p className="q-hero-hint">
                <Trans
                  t={t}
                  i18nKey="start.noHostYet"
                  values={{ command: "rein host" }}
                  components={{
                    pair: (
                      <button
                        type="button"
                        className="q-link"
                        onClick={() =>
                          navigate({
                            kind: "placeholder",
                            surface: "settings",
                            path: "/settings/devices",
                          })
                        }
                      />
                    ),
                    code: <span className="q-mono" />,
                  }}
                />
              </p>
            )}
          </section>
        )}
      </div>
    </main>
  );
}
