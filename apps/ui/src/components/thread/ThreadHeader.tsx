import {
  ChevronLeftIcon,
  FileDiffIcon,
  GitBranchIcon,
  GitForkIcon,
  LinkIcon,
  MoreHorizontalIcon,
  PanelRightIcon,
  PencilIcon,
  TerminalIcon,
} from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { useTitlebarTint } from "@/components/common/MachineMark";
import { SwapLabel } from "@/components/common/SwapLabel";
import { ThreadMenuItems } from "@/components/inbox/ThreadMenu";
import { pressPanelToggle } from "@/components/panel/panelFocus";
import { RenameThreadDialog } from "@/components/shell/lazyDialogs";
import { preloadPanes, warmOn } from "@/components/shell/lazyPanes";
import { SidebarReveal } from "@/components/shell/Sidebar";
import { ThreadForkLine } from "@/components/thread/ThreadForkLine";
import { ToolCallModeMenu } from "@/components/thread/ToolCallModeMenu";
import { useThreadProject } from "@/components/thread/threadProject";
import {
  Menu,
  MenuContent,
  MenuFooter,
  MenuGroup,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { CollapsedLabelTip, TruncatedText } from "@/components/ui/tips";
import { Tip } from "@/components/ui/tooltip";
import {
  OpenInWindowItem,
  useConversationWindowTitle,
} from "@/features/conversationWindow/OpenInWindowItem";
import { ThreadPullRequestBadge } from "@/features/forge/ThreadPullRequestBadge";
import { GitActions } from "@/features/git-actions/GitActions";
import {
  ProjectActionsMenu,
  ProjectActionsSection,
} from "@/features/projectConfig/ProjectActionsMenu";
import type { HostSummary, ThreadSummary } from "@/gen";
import { useHostSeed } from "@/hooks/use-host-seed";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { useViewportWidth } from "@/hooks/use-viewport-width";
import { isTurnRunning } from "@/lib/agent";
import { glyphForThread } from "@/lib/agentGlyph";
import { harnessSeed, threadHarnessLabel } from "@/lib/entities";
import { latestForkableTurn } from "@/lib/fork";
import { absoluteDateTime } from "@/lib/format";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { isSettled, isWorking } from "@/lib/inbox";
import { threadUrl } from "@/lib/router";
import { forkThread, panelFits, pushToast, setView, useApp } from "@/lib/store/appStore";
import type { StreamTurn } from "@/lib/store/projection";
import { cn } from "@/lib/utils";
import { isWaiting, threadWaits, waitsPhrase } from "@/lib/waits";
import { HarnessSwitch } from "./HarnessSwitch";

const NO_TURNS: StreamTurn[] = [];

/** The words a turn goes through: the state keeps the longest one's room. */
const STATE_WORDS = [
  "thinking",
  "searching",
  "reading",
  "editing",
  "runningTool",
  "needsApproval",
  "queued",
  "doneUnread",
] as const;

/**
 * The thread and IDE views each mount their own view switch, so choosing a
 * view from the keyboard unmounts the focused tab. The switch that mounts
 * next takes focus back onto its selected tab.
 */
let refocusViewTab = false;
const takeViewFocus = (node: HTMLElement | null) => {
  if (!node || !refocusViewTab) return;
  refocusViewTab = false;
  node.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus();
};

/** Each view's code loads when a pointer or focus reaches what opens it. */
const ideCode = warmOn(() => preloadPanes.ide());
const terminalCode = warmOn(() => preloadPanes.terminal());
const panelCode = warmOn(() => preloadPanes.rightPanel());

export function ViewCluster({
  terminalOpen = false,
  onToggleTerminal,
}: {
  terminalOpen?: boolean;
  onToggleTerminal?: (() => void) | undefined;
}) {
  "use memo";
  const { t } = useTranslation(["thread", "threadShell"]);
  const view = useApp((state) => state.ui.layout.view);
  const layout = useApp((state) => state.ui.layout);
  const viewportWidth = useViewportWidth();
  // Pressed means the panel is on screen, not that it was asked for.
  const panelOpen = layout.panelOpen && panelFits(layout, viewportWidth);
  return (
    <>
      <span ref={takeViewFocus} className="contents">
        <Tabs
          className="flex-row"
          value={view}
          onValueChange={(value) => {
            if (value !== "thread" && value !== "ide") return;
            refocusViewTab = document.activeElement?.getAttribute("role") === "tab";
            setView(value);
          }}
        >
          <Tip label={t("header.switchView")} command="view.toggle" type="description">
            <TabsList variant="segmented" aria-label={t("header.view")}>
              <TabsTab value="thread">{t("threadShell:header.thread")}</TabsTab>
              <TabsTab value="ide" {...ideCode}>
                IDE
              </TabsTab>
            </TabsList>
          </Tip>
        </Tabs>
      </span>
      {onToggleTerminal ? (
        <Tip label={t("header.terminal")} command="terminal.toggle">
          <button
            type="button"
            className={cn("q-ibtn", terminalOpen && "on")}
            aria-label={t("header.toggleTerminal")}
            aria-pressed={terminalOpen}
            {...terminalCode}
            onClick={onToggleTerminal}
          >
            <TerminalIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      ) : null}
      <Tip label={t("header.rightPanel")} command="panel.toggle">
        <button
          type="button"
          className={cn("q-ibtn", panelOpen && "on")}
          aria-label={t("header.rightPanel")}
          aria-pressed={panelOpen}
          {...panelCode}
          onClick={pressPanelToggle}
        >
          <PanelRightIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
    </>
  );
}

export function ThreadHeader({
  summary,
  host,
  onBack,
  terminalOpen = false,
  onToggleTerminal,
  onOpenPanel,
  stale = false,
}: {
  summary: ThreadSummary;
  host: HostSummary | undefined;
  onBack: () => void;
  terminalOpen?: boolean;
  onToggleTerminal?: () => void;
  onOpenPanel?: () => void;
  stale?: boolean;
}) {
  "use memo";
  const { t } = useTranslation(["thread", "threadShell"]);
  const [renaming, setRenaming] = useState(false);
  const [gitOpen, setGitOpen] = useState(false);
  useConversationWindowTitle(summary.title);
  const hostOnline = host?.online ?? false;
  // Busy while a turn runs, including one waiting on an approval, which T3's
  // Working predicate leaves out (the hand is raised): it decides whether an
  // offline or stale host reads as a problem below.
  const working = isWorking(summary) || isTurnRunning(summary);
  const turns = useApp((state) => state.logs[summary.thread_id]?.turns ?? NO_TURNS);
  const forkTurn = latestForkableTurn(turns);
  const project = useThreadProject(summary);
  const unreachable =
    summary.agent_state === "unreachable" ||
    summary.agent_state === "error" ||
    (working && !hostOnline);
  // A dropped connection outranks the last agent state: do not animate work
  // the daemon can no longer confirm.
  const glyph =
    stale && working && !unreachable
      ? { kind: "offline" as const, label: t("threadShell:glyph.lastSeenRunning") }
      : glyphForThread(summary, hostOnline);
  const isPhone = useIsPhone();
  const hostName = host?.name ?? summary.host;
  const hostFace = useHostSeed(host, summary.host);
  const tint = useTitlebarTint();
  // "Done 2m ago" reads a clock, ticking only while the label can show.
  const doneShown = !isSettled(summary) && summary.agent_state === "done";
  const now = useNow(doneShown ? 30_000 : null);
  const stateLabel =
    isWaiting(summary) && hostOnline
      ? t("header.waitingOn", { what: waitsPhrase(threadWaits(summary)) })
      : doneShown
        ? t("header.doneAge", {
            when: formatRelativeTime(summary.last_activity, now, {
              numeric: "auto",
              style: "narrow",
            }),
          })
        : glyph.label;

  const threadMenu = (
    <Menu>
      <Tip label={t("header.actions")} disabled={isPhone}>
        <MenuTrigger className={isPhone ? "navbtn" : "q-ibtn"} aria-label={t("header.actions")}>
          <MoreHorizontalIcon
            className={isPhone ? "q-icon s22" : "q-icon"}
            strokeWidth={1.5}
            aria-hidden
          />
        </MenuTrigger>
      </Tip>
      <MenuContent align="end" className="min-w-56">
        {isPhone ? <ProjectActionsSection summary={summary} /> : null}
        <ThreadMenuItems thread={summary} shortcuts label={t("threadShell:header.thread")} />
        <MenuSeparator />
        <MenuGroup>
          <MenuItem icon={<PencilIcon />} onSelect={() => setRenaming(true)}>
            {t("header.menu.rename")}
          </MenuItem>
          <MenuItem
            icon={<GitForkIcon />}
            disabled={!forkTurn}
            onSelect={() => {
              if (forkTurn) void forkThread(summary.thread_id, forkTurn);
            }}
          >
            {t("header.menu.fork")}
          </MenuItem>
          {/* A chat's folder is not a repository: nothing to commit or push. */}
          {summary.chat ? null : (
            <MenuItem icon={<GitBranchIcon />} onSelect={() => setGitOpen(true)}>
              {t("header.menu.git")}
            </MenuItem>
          )}
        </MenuGroup>
        <ToolCallModeMenu threadId={summary.thread_id} />
        <MenuSeparator />
        <OpenInWindowItem threadId={summary.thread_id} title={summary.title} />
        <MenuItem
          icon={<LinkIcon />}
          onSelect={() => {
            void navigator.clipboard
              ?.writeText(threadUrl(summary.thread_id))
              .then(() => pushToast({ title: t("header.menu.linkCopied"), variant: "success" }));
          }}
        >
          {t("header.menu.copyLink")}
        </MenuItem>
        <MenuSeparator />
        <MenuFooter>
          {t("header.menu.started", { time: absoluteDateTime(summary.last_activity) })}
        </MenuFooter>
      </MenuContent>
    </Menu>
  );

  const renameDialog = (
    <RenameThreadDialog
      threadId={summary.thread_id}
      initial={summary.title}
      open={renaming}
      onOpenChange={setRenaming}
    />
  );

  // On the phone the thread menu opens the panel; the one-click button lives
  // in the desktop header, beside the linked pull request.
  const gitActions = (showButton: boolean) =>
    summary.chat ? null : (
      <GitActions
        summary={summary}
        showButton={showButton}
        paused={summary.agent_state === "awaiting_approval"}
        panelOpen={gitOpen}
        onPanelOpenChange={setGitOpen}
      />
    );

  if (isPhone) {
    return (
      <>
        {renameDialog}
        {gitActions(false)}
        <div className={cn("q-ph-nav", tint && "q-tinted")} style={tint}>
          <button
            type="button"
            className="navbtn"
            aria-label={t("threadShell:header.back")}
            onClick={onBack}
          >
            <ChevronLeftIcon className="q-icon s22 -ms-1" strokeWidth={1.5} aria-hidden />
            {t("threadShell:header.inbox")}
          </button>
          <span className="ttl" />
          <div className="q-ph-nav-actions">
            {onToggleTerminal ? (
              <button
                type="button"
                className={cn("navbtn", terminalOpen && "on")}
                aria-label={t("header.toggleTerminal")}
                aria-pressed={terminalOpen}
                onClick={onToggleTerminal}
              >
                <TerminalIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
              </button>
            ) : null}
            {onOpenPanel ? (
              <button
                type="button"
                className="navbtn"
                aria-label={t("header.panels")}
                onClick={onOpenPanel}
              >
                <FileDiffIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
              </button>
            ) : null}
            {threadMenu}
          </div>
        </div>
        <div className="q-ph-th-title">
          <div className="q-ph-th-name" dir="auto" title={summary.title}>
            {summary.title}
          </div>
          <ThreadForkLine summary={summary} />
          <div className="q-ph-th-meta">
            <EntityAvatar seed={hostFace} kind="machine" label={hostName} size={16} />
            <span className="q-ph-th-host">{hostName}</span>
            <span className="q-sep">·</span>
            <EntityAvatar
              seed={harnessSeed(summary.host, summary.harness, summary.agent_id)}
              kind="harness"
              label={threadHarnessLabel(summary.harness, summary.agent_id)}
              size={14}
            />
            <HarnessSwitch summary={summary} />
            {/* The pull request and the state stay together at the trailing
                edge, and move to a second line together when they don't fit. */}
            <span className="q-ph-th-status">
              <ThreadPullRequestBadge threadId={summary.thread_id} />
              <span className={cn("q-th-state", summary.needs_attention && "q-accent")}>
                <AgentGlyph glyph={glyph} size={14} />
                <span title={stateLabel}>{stateLabel}</span>
              </span>
            </span>
          </div>
        </div>
      </>
    );
  }

  return (
    <header className={cn("q-th-head", tint && "q-tinted")} style={tint}>
      {renameDialog}
      <SidebarReveal />
      <div className="q-th-lead">
        <div className="q-th-titles">
          {/* Like T3 Code: the project, then the thread, on one line. The
            host, harness and branch sit under the composer, and the model and
            permission controls live in it. */}
          <div className="q-th-crumb">
            <span className="proj">
              <TruncatedText>{project}</TruncatedText>
            </span>
            <span className="q-sep" aria-hidden>
              /
            </span>
            <h1 className="q-th-name" dir="auto">
              <TruncatedText>{summary.title}</TruncatedText>
            </h1>
          </div>
          <ThreadForkLine summary={summary} />
        </div>
        {/* Both arrive a moment after the header, the badge with the forge's
          answer and the project's actions with `rein.json`. The badge stands
          by the title and the actions at the other end of the free room
          between them, so each takes its room from that, then from the title,
          and the badge never moves a button (ADR-299). */}
        <ThreadPullRequestBadge threadId={summary.thread_id} />
      </div>
      <ProjectActionsMenu summary={summary} />

      <CollapsedLabelTip label={stateLabel}>
        <div className={cn("q-th-state", summary.needs_attention && "q-accent")}>
          <AgentGlyph glyph={glyph} size={14} />
          <SwapLabel
            className="q-clabel"
            labels={[stateLabel, ...STATE_WORDS.map((word) => t(`threadShell:glyph.${word}`))]}
          />
        </div>
      </CollapsedLabelTip>

      <div className="q-th-actions">
        {/* Stop lives in the composer, in Send's place (Composer.tsx). */}
        {gitActions(true)}
        {threadMenu}
        <span className="q-vsep" />
        <ViewCluster terminalOpen={terminalOpen} onToggleTerminal={onToggleTerminal} />
      </div>
    </header>
  );
}
