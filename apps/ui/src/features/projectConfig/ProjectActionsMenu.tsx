import { PlayIcon } from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";

import {
  LoadedPane,
  lazyPane,
  PANE_NAMESPACES,
  PaneLoadBoundary,
} from "@/components/shell/lazyPanes";
import { Menu, MenuContent, MenuNote, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import type { ProjectConfigView, ThreadSummary } from "@/gen";
import { loadProjectConfig, useProjectConfig } from "./store";

/**
 * The rows' code, kept out of the startup bundle (ADR-147). It rides in the
 * thread extras chunk, which already holds what it uses, so it adds no chunk
 * of its own; it is asked for once a thread with a `rein.json` shows.
 */
const loadItems = () => import("@/features/threads/ThreadExtrasDialogs");
const rows = lazyPane(
  () => loadItems().then((module) => module?.ProjectActionsItems),
  PANE_NAMESPACES.threadExtras,
);

/**
 * The menu's rows, once their code is in. While it arrives the menu says it
 * is loading; when it did not arrive, Retry asks again.
 */
function Items(props: { summary: ThreadSummary; view: ProjectConfigView; label?: boolean }) {
  const { t } = useTranslation("common");
  return (
    <PaneLoadBoundary
      retry={rows.retry}
      failed={(retry, retrying) => (
        <MenuNote>
          <button type="button" className="q-btn" onClick={retry} disabled={retrying}>
            {t("retry")}
          </button>
        </MenuNote>
      )}
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={rows}
          props={props}
          fallback={<MenuNote>{t("loading")}</MenuNote>}
        />
      )}
    </PaneLoadBoundary>
  );
}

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
  const present = view?.present ?? false;
  useEffect(() => {
    if (present) void loadItems().catch(() => undefined);
  }, [present]);
  return present ? view : null;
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
        // The file may have changed on disk; the rows read the runs again.
        void loadProjectConfig(view.host, view.path);
      }}
    >
      <Tip label={t("projectActions.title")}>
        <MenuTrigger className="q-ibtn" aria-label={t("projectActions.title")}>
          <PlayIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
      </Tip>
      <MenuContent align="end" className="w-72 max-w-[calc(100vw-32px)]">
        <Items summary={summary} view={view} />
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
  useEffect(() => {
    if (!summary.chat) void loadProjectConfig(summary.host, summary.workspace_path);
  }, [summary.chat, summary.host, summary.workspace_path]);
  if (!view) return null;
  return (
    <>
      <Items summary={summary} view={view} label />
      <MenuSeparator />
    </>
  );
}
