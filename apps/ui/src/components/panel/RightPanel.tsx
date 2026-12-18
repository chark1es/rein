import { GlobeIcon, Maximize2Icon, Minimize2Icon, XIcon } from "lucide-react";
import { lazy, Suspense } from "react";
import { useTranslation } from "react-i18next";
import { BrowserPane, DevicePanel } from "@/components/shell/lazyPanes";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsCount, TabsList, TabsPanel, TabsTab } from "@/components/ui/tabs";
import { Tip } from "@/components/ui/tooltip";
import { useDevicesEnabled, useFrontClient } from "@/features/devices/devicesStore";
import { PreviewPanel } from "@/features/preview/PreviewPanel";
import { SideChatPanel } from "@/features/sideChats/SideChatPanel";
import { sideChatsOf } from "@/features/sideChats/sideChats";
import { useSubagentCount } from "@/features/subagents/subagentStore";
import type { ThreadSummary } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { formatNumber } from "@/lib/i18n";
import {
  openPreview,
  type PanelTab,
  setPanelTab,
  togglePanel,
  togglePanelMaximized,
  useApp,
} from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { ChangesSection } from "./ChangesSection";
import { usePanelChanges } from "./usePanelChanges";
import { WorkspaceFiles } from "./WorkspaceFiles";

/** The Subagents tab loads when it first opens, not at startup. */
const SubagentsPanel = lazy(() =>
  import("@/features/subagents/SubagentsPanel").then((module) => ({
    default: module.SubagentsPanel,
  })),
);

function SubagentsArriving() {
  return (
    <div className="q-insp-sec" aria-busy>
      <Skeleton shape="block" className="w-full" height={30} />
    </div>
  );
}

function workspaceName(path: string): string {
  return path.split("/").filter(Boolean).at(-1) ?? path;
}

/**
 * The one right panel: Changes, Files, Preview, Subagents, Side chat and,
 * while the computer's Labs → Devices is on, Device for the active thread.
 */
export function RightPanel({
  thread,
  ide = false,
  maximized = false,
}: {
  thread: ThreadSummary;
  ide?: boolean;
  /** Filling the window in place of the conversation (Cmd+Alt+E). */
  maximized?: boolean;
}) {
  const { t } = useTranslation("thread");
  const tab = useApp((state) => state.ui.layout.panelTab);
  const ideActivePath = useApp((state) => state.ui.ideActivePath);
  // Diffs only for the Changes tab's own diff stream; the IDE reads files itself.
  const changes = usePanelChanges(thread, tab === "changes" && !ide ? "all" : "none");
  const changeCount = changes.changes?.files.length ?? 0;
  const subagents = useSubagentCount(thread.thread_id);
  const subagentTotal = subagents.total;
  const sideChatCount = useApp((state) => sideChatsOf(state.threads, thread.thread_id).length);
  const preview = useApp((state) => state.ui.preview);
  const previewPath = preview?.threadId === thread.thread_id ? preview.path : null;
  const previewServer = preview?.threadId === thread.thread_id ? (preview.server ?? null) : null;
  const devicesOn = useDevicesEnabled(useFrontClient()) === true;

  return (
    <aside className="q-rp" aria-label={t("panel.label")}>
      {/* Windows only: the empty top strip the window controls sit over (ADR-131). */}
      <div className="q-rp-strip" aria-hidden="true" />
      <Tabs
        className="min-h-0 flex-1"
        value={tab}
        onValueChange={(value) => {
          if (value) setPanelTab(value as PanelTab);
        }}
      >
        <div className="q-rp-head">
          <TabsList
            aria-label={t("panel.tabs")}
            className={cn(
              "-mb-px h-auto min-w-0 flex-1 gap-4.5 @max-[380px]/rp:gap-2.5 @max-[440px]/rp:[:lang(es)_&]:gap-2.5",
              // A fifth tab (ADR-153) fits the default 400 px panel with
              // tighter gaps, rather than cutting every label.
              (devicesOn || tab === "device") && "@max-[520px]/rp:gap-2.5",
            )}
          >
            <TabsTab value="changes" className="shrink" title={t("panel.changes")}>
              <span className="min-w-0 truncate">{t("panel.changes")}</span>
              {changeCount > 0 ? <TabsCount>{formatNumber(changeCount)}</TabsCount> : null}
            </TabsTab>
            <TabsTab value="files" className="shrink" title={t("panel.files")}>
              <span className="min-w-0 truncate">{t("panel.files")}</span>
            </TabsTab>
            <TabsTab
              value="preview"
              className="shrink"
              title={previewPath ?? t("panel.previewHint")}
            >
              <span className="min-w-0 truncate">{t("panel.preview")}</span>
            </TabsTab>
            {/* The built-in browser (ADR-148); it says itself where it cannot run. */}
            {/* An icon, so five text tabs keep their words at the panel's width. */}
            <Tip label={t("panel.browser")}>
              <TabsTab value="browser" className="shrink-0" aria-label={t("panel.browser")}>
                <GlobeIcon className="q-icon" strokeWidth={1.5} aria-hidden />
              </TabsTab>
            </Tip>
            <TabsTab value="subagents" className="shrink" title={t("panel.subagents")}>
              <span className="min-w-0 truncate">{t("panel.subagents")}</span>
              {subagentTotal > 0 ? <TabsCount>{formatNumber(subagentTotal)}</TabsCount> : null}
              {subagents.waiting > 0 ? (
                <span className="q-pip" role="img" aria-label={t("panel.needsYou")} />
              ) : null}
            </TabsTab>
            {/* Side chats (ADR-112) get a tab once the thread has one, or while
                the person is asking the first. */}
            {sideChatCount > 0 || tab === "side-chat" ? (
              <TabsTab value="side-chat" className="shrink" title={t("panel.sideChat")}>
                <span className="min-w-0 truncate">{t("panel.sideChat")}</span>
                {sideChatCount > 0 ? <TabsCount>{formatNumber(sideChatCount)}</TabsCount> : null}
              </TabsTab>
            ) : null}
            {/* Devices (ADR-153) is a Labs feature: the tab is there while the
                computer's switch is on, or while it is the open tab. */}
            {devicesOn || tab === "device" ? (
              <TabsTab value="device" className="shrink" title={t("panel.device")}>
                <span className="min-w-0 truncate">{t("panel.device")}</span>
              </TabsTab>
            ) : null}
          </TabsList>
          <Tip
            label={maximized ? t("panel.restore") : t("panel.maximize")}
            command="panel.maximize"
          >
            <button
              type="button"
              className="q-ibtn"
              aria-label={maximized ? t("panel.restore") : t("panel.maximize")}
              aria-pressed={maximized}
              onClick={togglePanelMaximized}
            >
              {maximized ? (
                <Minimize2Icon className="q-icon" strokeWidth={1.5} aria-hidden />
              ) : (
                <Maximize2Icon className="q-icon" strokeWidth={1.5} aria-hidden />
              )}
            </button>
          </Tip>
          <Tip label={t("panel.close")} command="panel.toggle">
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("panel.close")}
              onClick={togglePanel}
            >
              <XIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        </div>

        <TabsPanel value="changes">
          <ChangesSection thread={thread} changes={changes} ide={ide} />
        </TabsPanel>
        <TabsPanel value="files">
          <WorkspaceFiles
            host={thread.host}
            workspace={thread.workspace_path}
            workspaceName={workspaceName(thread.workspace_path)}
            agentChanges={changes.changes}
            onOpenAgentChanges={() => setPanelTab("changes")}
            activePath={ide ? ideActivePath : null}
            agentChangesLabel={ide ? `${thread.title} · ${harnessLabel(thread.harness)}` : null}
            onOpenPreview={(path) => openPreview(path, thread.thread_id)}
          />
        </TabsPanel>
        <TabsPanel value="preview">
          <PreviewPanel
            key={`${thread.thread_id}:${previewPath ?? "empty"}`}
            thread={thread}
            path={previewPath}
            server={previewServer}
          />
        </TabsPanel>
        <TabsPanel value="browser">
          <BrowserPane thread={thread} />
        </TabsPanel>
        <TabsPanel value="subagents">
          <Suspense fallback={<SubagentsArriving />}>
            <SubagentsPanel thread={thread} />
          </Suspense>
        </TabsPanel>
        <TabsPanel value="side-chat">
          <SideChatPanel thread={thread} />
        </TabsPanel>
        <TabsPanel value="device" className="flex min-h-0 flex-1 flex-col">
          {tab === "device" ? <DevicePanel thread={thread} /> : null}
        </TabsPanel>
      </Tabs>
    </aside>
  );
}
