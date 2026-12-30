import { memo, type ReactNode, useEffect } from "react";
import { useTranslation } from "react-i18next";
import { EmptyState } from "@/components/common/EmptyState";
import { NoComputer } from "@/components/inbox/NoComputer";
import { PhoneInbox } from "@/components/inbox/PhoneInbox";
import { RegionBoundary } from "@/components/shell/ErrorBoundaries";
import {
  AddProjectDialog,
  AppUpdateRestartDialog,
  CommandPalette,
  CustomSnoozeDialog,
  GuestShareDialog,
  HarnessSwitchCommand,
  LinkPullRequestDialog,
  McpApprovalCard,
  NewThreadDialog,
  PromptLinkReview,
  preloadDialogs,
  ShortcutsDialog,
  ThreadArrangementSheet,
  UnpinConfirmDialog,
} from "@/components/shell/lazyDialogs";
import {
  AddComputerPage,
  AddSshPage,
  ApproveComputerPage,
  ConversationWindowAway,
  IdePane,
  IssuesPage,
  LibraryPage,
  MemoryPage,
  NewThreadView,
  PairingPage,
  PreviewPanel,
  ProjectConfigReviewDialog,
  PullRequestsPage,
  preloadPanes,
  RightPanel,
  SettingsPage,
  savesData,
  ThreadExtrasDialogs,
  ThreadPane,
  UsagePage,
  WelcomePage,
} from "@/components/shell/lazyPanes";
import { McpApprovalAnnouncer, McpApprovalsAway } from "@/components/shell/McpApprovalNotice";
import { OfflineBanner } from "@/components/shell/OfflineBanner";
import { PhoneConnectionStatus } from "@/components/shell/PhoneConnectionStatus";
import { PhoneNav } from "@/components/shell/PhoneNav";
import { QuitQuestion } from "@/components/shell/QuitQuestion";
import { DesktopReconnectToast } from "@/components/shell/ReconnectToast";
import { ShellSplit } from "@/components/shell/ShellSplit";
import { Sidebar, SidebarRail } from "@/components/shell/Sidebar";
import { WindowControls } from "@/components/shell/WindowControls";
import { ThreadErrorBoundary } from "@/components/thread/ThreadErrorBoundary";
import { Toaster } from "@/components/ui/sonner";
import { useWindowCapture } from "@/features/capture/listener";
import { DemoBanner } from "@/features/demo/DemoBanner";
import { closeGuestShare, useGuest } from "@/features/guest/guestStore";
import { ensureMcpEvents } from "@/features/mcp/inventory";
import { ensureMemoryEvents } from "@/features/memory/store";
import { InboxStart } from "@/features/newThread/InboxStart";
import { useUnreadTabTitle } from "@/features/notifications/tabTitle";
import { ensureProjectSync } from "@/features/projects/store";
import { NewDeviceNotice, useOwnWait, WaitingForApproval } from "@/features/remote/DeviceApprovals";
import { closeArrange, useArrangeOpen } from "@/features/threads/arrange";
import { closeCustomSnooze, useCustomSnooze } from "@/features/threads/customSnooze";
import { setRestartConfirming, useAppUpdate } from "@/features/updates/appUpdateStore";
import { useFirstRunWelcome } from "@/features/welcome/useFirstRunWelcome";
import { ensureWorkflowEvents } from "@/features/workflows/store";
import { WslFallbackNotice } from "@/features/wsl/WslFallbackNotice";
import type { ThreadSummary } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useViewportWidth } from "@/hooks/use-viewport-width";
import { keepFocus } from "@/lib/focus";
import { useBackLayer } from "@/lib/platform/backStack";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import { useDesktopQuitShortcut } from "@/lib/platform/desktopShell";
import { goUp, leavePage } from "@/lib/platform/goBack";
import { usePhoneDrawn } from "@/lib/platform/phoneDrawn";
import {
  type AppState,
  closeAddProject,
  closeLinkPullRequest,
  closeNewThread,
  closeNewThreadChooser,
  closePalette,
  closeShortcuts,
  collapsePreview,
  getState,
  panelPlacement,
  setPanelWidth,
  setSidebarWidth,
  setUi,
  setView,
  useApp,
} from "@/lib/store/appStore";
import { frontPane, threadKey } from "@/lib/store/pageOwner";
import { shownThreads } from "@/lib/store/pendingPatches";
import { activeThread } from "@/lib/thread-selection";

/**
 * The inbox's empty detail pane routes into the one new-thread flow (the
 * project chooser and the draft); see `InboxStart`.
 */
export const InboxDetailEmpty = InboxStart;

function Surface({ surface, path }: { surface: string; path: string }) {
  switch (surface) {
    case "pulls":
      return <PullRequestsPage />;
    case "issues":
      return <IssuesPage />;
    case "library":
      return <LibraryPage path={path} />;
    case "usage":
      return <UsagePage />;
    case "memory":
      return <MemoryPage path={path} />;
    case "settings":
      return <SettingsPage section={path.split("/")[2]} />;
    case "pairing":
      return <PairingPage />;
    case "add":
      return path === "/add/ssh" ? <AddSshPage /> : <AddComputerPage />;
    case "welcome":
      return <WelcomePage />;
    case "approve":
      return <ApproveComputerPage />;
    default:
      return <InboxDetailEmpty />;
  }
}

function PhoneIdeNotice() {
  const { t } = useTranslation("shell");
  return (
    <main className="q-main" aria-label="IDE">
      <EmptyState
        fill
        title={t("phoneIde.title")}
        description={t("phoneIde.body")}
        action={
          <button type="button" className="q-btn secondary" onClick={() => goUp({ kind: "inbox" })}>
            {t("phoneIde.back")}
          </button>
        }
      />
    </main>
  );
}

/**
 * An overlay, banner or dialog in its own error boundary: if it fails to
 * draw, it closes (with a toast) and the rest of the window keeps working.
 * Moving to another screen gives it another try.
 */
function guard(
  region: string,
  resetKey: string | boolean,
  node: ReactNode,
  close?: () => void,
): ReactNode {
  return (
    <RegionBoundary
      key={region}
      region={region}
      resetKey={resetKey}
      fallback="hidden"
      onFail={() => {
        if (resetKey === true) close?.();
      }}
    >
      {node}
    </RegionBoundary>
  );
}

/**
 * Add project inside its own boundary. A failure runs the normal close, so a
 * chooser waiting on the add is released and what the dialog closed opens
 * again; the boundary resets whenever the dialog opens or closes, so the next
 * opening draws it afresh instead of staying invisible.
 */
export function AddProjectRegion() {
  const open = useApp((state) => state.ui.addProjectOpen);
  return (
    <RegionBoundary
      region="add-project"
      resetKey={open}
      fallback="hidden"
      onFail={() => {
        if (getState().ui.addProjectOpen) closeAddProject();
      }}
    >
      <AddProjectDialog />
    </RegionBoundary>
  );
}

/**
 * One toaster outside the layout switch, so toasts on screen stay put when
 * the window crosses the phone breakpoint; it moves itself between corners.
 * Add project is one dialog there too (ADR-134 rule 4): its own work (a
 * request waiting for its reply, a clone or an import it shows) belongs to
 * the opening that sent it, so a layout change must never mount it again.
 */
export function AppShell() {
  // Closing the desktop window only hides or minimizes it; Ctrl+Q quits on
  // Windows and Linux, where there is no app menu to carry it.
  useDesktopQuitShortcut();
  // The desktop shell's window captures land in the draft on screen (ADR-154).
  useWindowCapture();
  useUnreadTabTitle();
  // A fresh desktop install opens the Welcome page once (ADR-116).
  useFirstRunWelcome();
  // A button that goes busy or away never drops the keyboard's place (ADR-299).
  useEffect(() => keepFocus(), []);
  return (
    <>
      <ShellLayout />
      <AddProjectRegion />
      <PromptLinkReview />
      <QuitQuestion />
      <McpApprovalAnnouncer />
      <Toaster />
    </>
  );
}

/** The thread the IDE, the right panel and the dialogs follow, worked out once per thread list. */
let followed: {
  threads: Record<string, ThreadSummary>;
  selectedId: string | null;
  thread: ThreadSummary | null;
} | null = null;

function followedThread(state: AppState): ThreadSummary | null {
  const threads = shownThreads(state);
  const selectedId = state.ui.selectedThreadId;
  if (followed?.threads !== threads || followed.selectedId !== selectedId) {
    followed = { threads, selectedId, thread: activeThread(threads, selectedId) };
  }
  return followed.thread;
}

/*
 * The layout draws again for its own reasons (a panel's width, the open
 * thread's state). What it holds reads the store itself, so none of it draws
 * again with it unless what it is given changed (ADR-114).
 */
const ShownSidebar = memo(Sidebar);
const ShownRail = memo(SidebarRail);
const ShownInbox = memo(PhoneInbox);
const ShownThread = memo(ThreadPane);
const ShownIde = memo(IdePane);
const ShownPanel = memo(RightPanel);
const ShownDraft = memo(NewThreadView);
const ShownStart = memo(InboxDetailEmpty);
const ShownSettings = memo(SettingsPage);
const ShownSurface = memo(Surface);

/**
 * Each dialog and sheet in its own boundary, shared by both layouts. It reads
 * which of them are open, so opening one draws no page.
 */
const ShellDialogs = memo(function ShellDialogs({
  thread,
  routeKey,
}: {
  thread: ThreadSummary | null;
  routeKey: string;
}) {
  const paletteOpen = useApp((state) => state.ui.paletteOpen);
  const chooserOpen = useApp((state) => state.ui.newThreadChooserOpen);
  const shortcutsOpen = useApp((state) => state.ui.shortcutsOpen);
  const unpinOpen = useApp((state) => state.ui.unpinConfirm !== null);
  const linkPrOpen = useApp((state) => state.ui.linkPrOpen);
  const sharing = useGuest().dialogThreadId !== null;
  const snoozing = useCustomSnooze() !== null;
  const arranging = useArrangeOpen();
  return (
    <>
      {guard("new-thread-dialog", chooserOpen, <NewThreadDialog />, closeNewThreadChooser)}
      {guard("guest-share", sharing, <GuestShareDialog />, closeGuestShare)}
      {guard("command-palette", paletteOpen, <CommandPalette />, closePalette)}
      {guard("harness-switch", routeKey, <HarnessSwitchCommand />)}
      {guard(
        "link-pull-request",
        linkPrOpen,
        <LinkPullRequestDialog open={linkPrOpen} thread={thread} onClose={closeLinkPullRequest} />,
        closeLinkPullRequest,
      )}
      {guard("shortcuts", shortcutsOpen, <ShortcutsDialog />, closeShortcuts)}
      {guard("unpin-confirm", unpinOpen, <UnpinConfirmDialog />, () =>
        setUi({ unpinConfirm: null }),
      )}
      {guard("custom-snooze", snoozing, <CustomSnoozeDialog />, closeCustomSnooze)}
      {guard("thread-arrangement", arranging, <ThreadArrangementSheet />, closeArrange)}
      {guard("thread-extras", routeKey, <ThreadExtrasDialogs />)}
      {guard("project-config-review", routeKey, <ProjectConfigReviewDialog />)}
    </>
  );
});

function ShellLayout() {
  const { t } = useTranslation(["sidebar", "threadShell"]);
  const route = useApp((state) => state.ui.route);
  const layout = useApp((state) => state.ui.layout);
  const thread = useApp(followedThread);
  /**
   * Whose threads are on screen. What shows one keeps things of its own (a box, a
   * recording, an open sheet), and a restored copy of a thread on another computer has
   * the same id. So the panes are mounted anew for another computer.
   */
  const pane = useApp(() => frontPane());
  const updating = useAppUpdate((view) => view.confirming);
  /** The new-thread draft takes the main view, like T3 Code's draft chat. */
  const draftOpen = useApp((state) => state.ui.newThreadOpen);
  // A window for one conversation: no sidebar, no draft, and no page but the
  // thread.
  const dedicated = isConversationWindow();
  const drafting = draftOpen && !dedicated;
  const isPhone = useIsPhone();
  const noComputer = useApp((state) => state.noComputer);
  // A device waiting for approval sees only its code (ADR-121).
  const ownWait = useOwnWait();
  // A region that failed to draw tries again on another screen.
  const routeKey = JSON.stringify(route);
  // The relay can hand this daemon a shared call at any time, so the approval
  // stream must run before the owner visits the MCP screen.
  useEffect(() => {
    ensureMcpEvents();
    // Memory's entry points appear once the daemon says it has memory and
    // Labs → Memory is on; the settings read after each handshake says both.
    ensureMemoryEvents();
    // Workflow questions raise a notification and a count while the page is
    // closed (ADR-152); the settings read after each handshake gates them.
    ensureWorkflowEvents();
  }, []);
  // Every connected computer's projects load as it connects and stay loaded
  // (ADR-134), whether or not the sidebar is open: the thread header and the
  // new-thread chooser name them too.
  useEffect(() => {
    ensureProjectSync();
  }, []);
  // Warm the conversation, draft and common modal chunks once first paint is
  // idle, so opening a thread, draft or palette feels instant without slowing boot.
  useEffect(() => {
    if (import.meta.env.MODE === "test") return;
    const warm = () => {
      void preloadPanes.thread().catch(() => undefined);
      if (!isPhone) void preloadPanes.newThread().catch(() => undefined);
      void preloadPanes.threadExtras().catch(() => undefined);
      preloadDialogs.commandPalette();
      preloadDialogs.newThread();
      preloadDialogs.addProject();
      preloadDialogs.phonePanel();
      // The code font too: arriving on the first screen that shows a path, it
      // would redraw words already being read at another width (ADR-299).
      void document.fonts?.load('12px "Geist Mono Variable"').catch(() => undefined);
    };
    // Then the two panels one key away on the desktop: larger, so they wait for
    // a second quiet moment, and a phone or a data saver loads them on demand.
    const warmPanels = () => {
      void preloadPanes.rightPanel().catch(() => undefined);
      void preloadPanes.terminal().catch(() => undefined);
    };
    const idle = window.requestIdleCallback;
    const panels = !isPhone && !savesData();
    if (typeof idle === "function") {
      let handle = idle(
        () => {
          warm();
          if (panels) handle = idle(warmPanels, { timeout: 5_000 });
        },
        { timeout: 2_000 },
      );
      return () => window.cancelIdleCallback?.(handle);
    }
    let timer = window.setTimeout(() => {
      warm();
      if (panels) timer = window.setTimeout(warmPanels, 1_500);
    }, 800);
    return () => window.clearTimeout(timer);
  }, [isPhone]);
  const isThread = route.kind === "thread";
  /** The conversation is not on screen in its own window: only the way back is. */
  const away = dedicated && !isThread;
  const sidebarOpen = layout.sidebarOpen && !dedicated;
  // Pushed screens with their own back button: no tab bar under them.
  const pairing =
    route.kind === "placeholder" &&
    (route.surface === "pairing" || route.surface === "add" || route.surface === "approve");
  const surface =
    route.kind === "hosts" ? (
      <ShownSettings section="hosts" />
    ) : route.kind === "placeholder" ? (
      <ShownSurface surface={route.surface} path={route.path} />
    ) : null;
  // The phone inbox reports for itself once its rows or empty state show.
  usePhoneDrawn(!isPhone || !!ownWait || drafting || away || route.kind !== "inbox");
  const ide = layout.view === "ide" && !isPhone && !away && (isThread || route.kind === "ide");
  const preview = useApp((state) => state.ui.preview);
  const previewExpanded = useApp((state) => state.ui.previewExpanded);
  const panelMaximized = useApp((state) => state.ui.panelMaximized);
  const viewportWidth = useViewportWidth();
  const panelAt = panelPlacement({
    route,
    layout,
    drafting,
    panelMaximized,
    hasThread: thread !== null,
    phone: isPhone,
    viewportWidth,
  });
  const showPanel = panelAt === "beside" && !away;
  const expandedPreview =
    !isPhone &&
    previewExpanded &&
    preview !== null &&
    thread !== null &&
    preview.threadId === thread.thread_id &&
    (isThread || ide);
  // Cmd+Alt+E: the right panel fills the window in place of the conversation.
  const maximizedPanel = !isPhone && panelAt === "maximized" && !away ? thread : null;
  // What stands over a screen without being one of its own (ADR-260): Back
  // takes the topmost away and stays on the thread. `NewThreadView` says so
  // for itself, but only once its code is here.
  const covered = drafting
    ? isPhone || route.kind !== "inbox"
    : !isPhone && (maximizedPanel !== null || expandedPreview || (ide && isThread));
  useBackLayer(covered && !ownWait, () => {
    if (drafting) closeNewThread();
    else if (maximizedPanel) setUi({ panelMaximized: false });
    else if (expandedPreview) collapsePreview();
    else setView("thread");
  });
  if (isPhone) {
    return (
      <div className="q-app q-ph" style={{ flexDirection: "column", height: "100%", minHeight: 0 }}>
        {guard("banners", routeKey, <DemoBanner />)}
        {guard("app-update", updating, <AppUpdateRestartDialog />, () =>
          setRestartConfirming(false),
        )}
        <div className="q-ph-content relative flex min-h-0 flex-1 flex-col">
          <div className="q-ph-indicators">
            {guard("devices", routeKey, <NewDeviceNotice phone />)}
            {noComputer
              ? null
              : guard(
                  "connection",
                  routeKey,
                  <PhoneConnectionStatus threadsOnScreen={!surface && !drafting} />,
                )}
          </div>
          {guard(
            "notices",
            routeKey,
            <div className="q-notice-float">
              {guard("mcp-approval", routeKey, <McpApprovalCard />)}
              <McpApprovalsAway className="q-notice-card" />
              <WslFallbackNotice />
            </div>,
          )}
          <RegionBoundary
            region="main"
            resetKey={`${routeKey}${drafting}`}
            className="q-main"
            // The nav bar failed with the screen, and not every one has tabs.
            onBack={
              ownWait
                ? undefined
                : drafting
                  ? closeNewThread
                  : route.kind === "inbox"
                    ? undefined
                    : leavePage
            }
          >
            {ownWait ? (
              <WaitingForApproval wait={ownWait} />
            ) : drafting ? (
              <ShownDraft />
            ) : away ? (
              <ConversationWindowAway />
            ) : route.kind === "ide" ? (
              <PhoneIdeNotice />
            ) : isThread ? (
              <ThreadErrorBoundary threadId={route.threadId}>
                <ShownThread key={pane} threadId={route.threadId} />
              </ThreadErrorBoundary>
            ) : (
              (surface ?? <ShownInbox />)
            )}
          </RegionBoundary>
        </div>
        {isThread || route.kind === "ide" || pairing || drafting || dedicated
          ? null
          : guard("phone-nav", routeKey, <PhoneNav />)}

        <ShellDialogs thread={thread} routeKey={routeKey} />
      </div>
    );
  }

  const main = ownWait ? (
    <WaitingForApproval wait={ownWait} />
  ) : drafting ? (
    <ShownDraft />
  ) : away ? (
    <ConversationWindowAway />
  ) : maximizedPanel ? (
    <main className="q-main q-rp-max">
      <ShownPanel key={pane} thread={maximizedPanel} ide={ide} maximized />
    </main>
  ) : expandedPreview ? (
    <PreviewPanel
      key={threadKey(thread.thread_id, preview.path)}
      thread={thread}
      path={preview.path}
      server={preview.server ?? null}
      variant="full"
    />
  ) : ide ? (
    <ShownIde key={pane} />
  ) : isThread ? (
    <ThreadErrorBoundary threadId={route.threadId}>
      <ShownThread key={pane} threadId={route.threadId} />
    </ThreadErrorBoundary>
  ) : surface ? (
    surface
  ) : noComputer ? (
    // A phone app wider than the phone breakpoint (rotated, or a tablet) has
    // nothing to connect to either: the same empty state, not a blank pane.
    <main className="q-main">
      <NoComputer />
    </main>
  ) : (
    <ShownStart />
  );

  const panelBeside = Boolean(showPanel && thread && !maximizedPanel);
  // The `.q-rp-max` branch of `main` above is the one drawn.
  const panelMaxDrawn = !ownWait && !drafting && maximizedPanel !== null;

  return (
    // The sidebar and the right panel, as attributes the chrome rules in
    // quiet.css read. A `.q-app:has(…)` there instead would make every
    // insertion in the thread restyle much of the app (WP32).
    <div
      className="q-app"
      data-sidebar={sidebarOpen ? "open" : undefined}
      data-panel={panelBeside ? "beside" : panelMaxDrawn ? "maximized" : undefined}
    >
      <ShellSplit
        side="start"
        pane={
          sidebarOpen ? (
            <RegionBoundary region="sidebar">
              <ShownSidebar />
            </RegionBoundary>
          ) : null
        }
        width={layout.sidebarWidth}
        min={240}
        max={420}
        label={t("sidebar:resize")}
        onWidth={setSidebarWidth}
      >
        {guard(
          "banners",
          routeKey,
          <>
            <DemoBanner />
            {noComputer ? null : <DesktopReconnectToast threadsOnScreen={!surface} />}
          </>,
        )}
        {guard("app-update", updating, <AppUpdateRestartDialog />, () =>
          setRestartConfirming(false),
        )}
        <ShellSplit
          side="end"
          pane={
            panelBeside && thread ? (
              <RegionBoundary region="panel" resetKey={thread.thread_id}>
                <ShownPanel key={pane} thread={thread} ide={ide} />
              </RegionBoundary>
            ) : null
          }
          width={layout.panelWidth}
          min={320}
          max={640}
          label={t("threadShell:panel.resize")}
          onWidth={setPanelWidth}
        >
          <div className="flex min-h-0 min-w-0 flex-1">
            {dedicated ? null : guard("sidebar-rail", "", <ShownRail />)}
            <div className="q-pane-host">
              {guard(
                "notices",
                routeKey,
                <NoticeFloat
                  routeKey={routeKey}
                  beside={surface ? "surface" : "threads"}
                  sidebar={!dedicated}
                />,
              )}
              <RegionBoundary region="main" resetKey={routeKey} className="q-main">
                {main}
              </RegionBoundary>
              {/* Windows and Linux: the drag strip over a headerless pane's top (ADR-131). */}
              <div className="q-pane-strip" aria-hidden="true" />
            </div>
          </div>
        </ShellSplit>
      </ShellSplit>

      <ShellDialogs thread={thread} routeKey={routeKey} />
      {/* Windows only: the window's own minimize, maximize and close (ADR-131). */}
      {guard("window-controls", "", <WindowControls />)}
    </div>
  );
}

/**
 * What arrives by itself (ADR-299): a shared tool's approval, the connection,
 * a new device and the WSL notice. Cards floating over the top of the
 * screen, under its header row, so none of them pushes the screen down. First
 * in the pane so their buttons come before the content in the tab order. Each
 * card is a direct child: the native browser page hides under the ones that
 * meet it (`noticeOverPage`).
 */
function NoticeFloat({
  routeKey,
  beside,
  sidebar,
}: {
  routeKey: string;
  beside: "surface" | "threads";
  /** The window has a sidebar, open or not: requests put away are listed there. */
  sidebar: boolean;
}) {
  return (
    <div className="q-notice-float">
      {guard("mcp-approval", routeKey, <McpApprovalCard />)}
      {sidebar ? null : <McpApprovalsAway className="q-notice-card" />}
      {guard("connection", routeKey, <OfflineBanner beside={beside} />)}
      <NewDeviceNotice />
      <WslFallbackNotice />
    </div>
  );
}
