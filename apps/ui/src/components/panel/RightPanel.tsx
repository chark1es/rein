import "@/styles/panels.css";
import "@/styles/viewParts.css";

import {
  BotIcon,
  EyeIcon,
  FileDiffIcon,
  FolderTreeIcon,
  GlobeIcon,
  type LucideIcon,
  Maximize2Icon,
  MessagesSquareIcon,
  Minimize2Icon,
  SmartphoneIcon,
  XIcon,
} from "lucide-react";
import { lazy, type ReactNode, Suspense, useEffect, useRef } from "react";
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
  togglePanelMaximized,
  useApp,
} from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { ChangesSection } from "./ChangesSection";
import { pressPanelToggle, usePanelFocusReturn } from "./panelFocus";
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
 * A panel tab: its icon, its name and a count. Below the width where every
 * name fits, only the open tab spells its name out; the others keep theirs
 * for screen readers and as the tooltip, so no label is ever cut.
 */
function PanelTabItem({
  value,
  icon: Icon,
  label,
  hint,
  crowded,
  children,
}: {
  value: PanelTab;
  icon: LucideIcon;
  label: string;
  /** Said on hover in place of the name. */
  hint?: string;
  /** More than the five standing tabs, which need a wider panel. */
  crowded: boolean;
  children?: ReactNode;
}) {
  return (
    <Tip lazy label={hint ?? label} silent={hint === undefined}>
      <TabsTab
        value={value}
        // The hit area reaches halfway into the gaps around a lone icon.
        className="group/ptab before:absolute before:-inset-x-2 before:inset-y-0 data-selected:shrink"
      >
        <Icon className="q-icon" strokeWidth={1.5} aria-hidden />
        <span
          className={cn(
            "min-w-0 truncate",
            crowded
              ? "@max-[780px]/rp:group-not-data-selected/ptab:sr-only"
              : "@max-[620px]/rp:group-not-data-selected/ptab:sr-only",
          )}
        >
          {label}
        </span>
        {children}
      </TabsTab>
    </Tip>
  );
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
  const { t } = useTranslation(["thread", "threadShell"]);
  const tab = useApp((state) => state.ui.layout.panelTab);
  const panel = useRef<HTMLElement>(null);
  usePanelFocusReturn(panel);
  const ideActivePath = useApp((state) => state.ui.ideActivePath);
  const ideShown = useApp((state) => state.ui.ideShown ?? null);
  // Diffs only for the Changes tab's own diff stream; the IDE reads files itself.
  // The Files tab names the turn's files and lines, so it keeps the list fresh too.
  const changes = usePanelChanges(
    thread,
    tab === "changes" && !ide ? "near" : "none",
    tab === "changes" || tab === "files",
  );
  // What the IDE had on screen was shown as well as what neared the view here. It can
  // still name the last thread's file when this one is drawn first.
  const { showNear } = changes;
  const isOwn =
    ideShown?.threadId === thread.thread_id && ideShown.workspace === thread.workspace_path;
  const ideShownPath = ide && isOwn ? ideShown.path : null;
  useEffect(() => {
    if (ideShownPath !== null) showNear([ideShownPath]);
  }, [ideShownPath, showNear]);
  const changeCount = changes.changes?.files.length ?? 0;
  const subagents = useSubagentCount(thread.thread_id);
  const subagentTotal = subagents.total;
  const sideChatCount = useApp((state) => sideChatsOf(state.threads, thread.thread_id).length);
  const preview = useApp((state) => state.ui.preview);
  const previewPath = preview?.threadId === thread.thread_id ? preview.path : null;
  const previewServer = preview?.threadId === thread.thread_id ? (preview.server ?? null) : null;
  const devicesOn = useDevicesEnabled(useFrontClient()) === true;
  const sideChatTab = sideChatCount > 0 || tab === "side-chat";
  const deviceTab = devicesOn || tab === "device";
  const crowded = sideChatTab || deviceTab;

  return (
    <aside ref={panel} className="q-rp" aria-label={t("threadShell:panel.label")}>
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
            className="-mb-px h-auto min-w-0 flex-1 gap-4.5 @max-[380px]/rp:gap-3.5"
          >
            <PanelTabItem
              value="changes"
              icon={FileDiffIcon}
              label={t("panel.changes")}
              crowded={crowded}
            >
              {changeCount > 0 ? <TabsCount>{formatNumber(changeCount)}</TabsCount> : null}
            </PanelTabItem>
            <PanelTabItem
              value="files"
              icon={FolderTreeIcon}
              label={t("panel.files")}
              crowded={crowded}
            />
            <PanelTabItem
              value="preview"
              icon={EyeIcon}
              label={t("threadShell:panel.preview")}
              hint={previewPath ?? t("panel.previewHint")}
              crowded={crowded}
            />
            {/* The built-in browser (ADR-148); it says itself where it cannot run. */}
            <PanelTabItem
              value="browser"
              icon={GlobeIcon}
              label={t("threadShell:panel.browser")}
              crowded={crowded}
            />
            <PanelTabItem
              value="subagents"
              icon={BotIcon}
              label={t("panel.subagents")}
              crowded={crowded}
            >
              {subagentTotal > 0 ? <TabsCount>{formatNumber(subagentTotal)}</TabsCount> : null}
              {subagents.waiting > 0 ? (
                <span className="q-pip" role="img" aria-label={t("panel.needsYou")} />
              ) : null}
            </PanelTabItem>
            {/* Side chats (ADR-112) get a tab once the thread has one, or while
                the person is asking the first. */}
            {sideChatTab ? (
              <PanelTabItem
                value="side-chat"
                icon={MessagesSquareIcon}
                label={t("panel.sideChat")}
                crowded={crowded}
              >
                {sideChatCount > 0 ? <TabsCount>{formatNumber(sideChatCount)}</TabsCount> : null}
              </PanelTabItem>
            ) : null}
            {/* Devices (ADR-153) is a Labs feature: the tab is there while the
                computer's switch is on, or while it is the open tab. */}
            {deviceTab ? (
              <PanelTabItem
                value="device"
                icon={SmartphoneIcon}
                label={t("panel.device")}
                crowded={crowded}
              />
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
              onClick={pressPanelToggle}
            >
              <XIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        </div>

        <TabsPanel value="changes">
          <ChangesSection key={thread.thread_id} thread={thread} changes={changes} ide={ide} />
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
          <SideChatPanel key={thread.thread_id} thread={thread} />
        </TabsPanel>
        <TabsPanel value="device" className="flex min-h-0 flex-1 flex-col">
          {tab === "device" ? <DevicePanel thread={thread} /> : null}
        </TabsPanel>
      </Tabs>
    </aside>
  );
}
