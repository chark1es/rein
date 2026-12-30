import {
  Component,
  type ComponentProps,
  type ErrorInfo,
  Fragment,
  type ReactNode,
  useEffect,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import {
  DialogArriving,
  type LazyPane,
  LoadedPane,
  lazyPane,
  PaneLoadBoundary,
  returnFocusIfLost,
  useModalOpener,
} from "@/components/shell/lazyPanes";
import { ModalLoadFailed, PendingModalFrame } from "@/components/shell/PendingModalFrame";
import { closeGuestShare, useGuest } from "@/features/guest/guestStore";
import { foldMcpApproval, useMcpApprovalCards } from "@/features/mcp/approvals";
import {
  closePromptLink,
  usePromptLinkOffer,
  watchPromptLinks,
} from "@/features/promptLinks/offers";
import { closeArrange, useArrangeOpen } from "@/features/threads/arrange";
import { closeCustomSnooze, useCustomSnooze } from "@/features/threads/customSnooze";
import {
  setRestartConfirming,
  startAppUpdates,
  useAppUpdate,
} from "@/features/updates/appUpdateStore";
import type { ThreadSummary } from "@/gen";
import { approvalOnScreen } from "@/hooks/approvalShortcut";
import type { Namespace } from "@/lib/i18n";
import { noteRenderCrash } from "@/lib/renderHealth";
import {
  closeAddProject,
  closeNewThreadChooser,
  closePalette,
  closeShortcuts,
  getState,
  setUi,
  useApp,
} from "@/lib/store/appStore";
import { threadKey } from "@/lib/store/pageOwner";
import { activeThread } from "@/lib/thread-selection";
import { RegionBoundary } from "./ErrorBoundaries";

/*
 * Dialogs, sheets and overlays that are never open on first paint. Each
 * wrapper subscribes only to the state that opens it, stays unmounted until
 * opened for the first time, then remains mounted across close so exit
 * transitions (`data-ending-style`) and dialog state lifetimes match the
 * eager mounts. While a chunk is arriving or if it fails, a lightweight
 * accessible frame owns focus, handles Escape/Close, and offers Retry without
 * caching a rejected import.
 */

/**
 * The i18n namespaces each lazy screen needs before its first render. Each
 * loader awaits its list with the code, so a screen never shows a raw key.
 * Tests preload from these lists, and `scripts/bundle-report.mjs` checks that
 * every lazy namespace a screen's static code reads is in its list
 * (docs/performance.md).
 */
export const DIALOG_NAMESPACES = {
  commandPalette: ["commands", "dialogs", "settings"],
  newThreadDialog: ["dialogs", "commands"],
  shortcutsDialog: ["commands", "settings"],
  customSnoozeDialog: ["dialogs"],
  threadArrangementSheet: ["dialogs"],
  unpinConfirmDialog: [],
  linkPullRequestDialog: ["pullRequests", "dialogs"],
  guestShareDialog: ["thread", "dialogs"],
  addProjectDialog: ["dialogs"],
  appUpdateRestartDialog: [],
  harnessSwitchSheet: ["thread", "dialogs", "composer"],
  mcpApprovalCard: ["library"],
  phonePanelSheet: ["thread", "ide", "preview", "dialogs", "memory"],
  phoneApprovalSheet: [],
  rewindDialog: ["dialogs"],
  renameThreadDialog: ["dialogs"],
  gitActionsDialog: ["dialogs", "pullRequests"],
  createPullRequestDialog: ["dialogs", "pullRequests"],
  gitDefaultBranchConfirmDialog: ["dialogs"],
  renameComputerDialog: ["settings", "dialogs"],
  promptLinkReview: ["navigation"],
  unsentDialog: [],
  unreadableDialog: ["dialogs"],
} as const satisfies Record<string, readonly Namespace[]>;

const commandPalette = lazyPane(
  () => import("@/components/dialogs/CommandPalette").then((module) => module?.CommandPalette),
  DIALOG_NAMESPACES.commandPalette,
);
const newThreadDialog = lazyPane(
  () => import("@/components/dialogs/NewThreadDialog").then((module) => module?.NewThreadDialog),
  DIALOG_NAMESPACES.newThreadDialog,
);
const shortcutsDialog = lazyPane(
  () => import("@/components/dialogs/ShortcutsDialog").then((module) => module?.ShortcutsDialog),
  DIALOG_NAMESPACES.shortcutsDialog,
);
const customSnoozeDialog = lazyPane(
  () =>
    import("@/components/inbox/CustomSnoozeDialog").then((module) => module?.CustomSnoozeDialog),
  DIALOG_NAMESPACES.customSnoozeDialog,
);
const threadArrangementSheet = lazyPane(
  () =>
    import("@/components/inbox/ThreadArrangementSheet").then(
      (module) => module?.ThreadArrangementSheet,
    ),
  DIALOG_NAMESPACES.threadArrangementSheet,
);
const unpinConfirmDialog = lazyPane(
  () =>
    import("@/components/inbox/UnpinConfirmDialog").then((module) => module?.UnpinConfirmDialog),
  DIALOG_NAMESPACES.unpinConfirmDialog,
);
const linkPullRequestDialog = lazyPane(
  () =>
    import("@/features/forge/LinkPullRequestDialog").then(
      (module) => module?.LinkPullRequestDialog,
    ),
  DIALOG_NAMESPACES.linkPullRequestDialog,
);
const guestShareDialog = lazyPane(
  () => import("@/features/guest/GuestShareDialog").then((module) => module?.GuestShareDialog),
  DIALOG_NAMESPACES.guestShareDialog,
);
const addProjectDialog = lazyPane(
  () => import("@/features/projects/AddProjectDialog").then((module) => module?.AddProjectDialog),
  DIALOG_NAMESPACES.addProjectDialog,
);
const appUpdateRestartDialog = lazyPane(
  () =>
    import("@/features/updates/AppUpdateRestartDialog").then(
      (module) => module?.AppUpdateRestartDialog,
    ),
  DIALOG_NAMESPACES.appUpdateRestartDialog,
);
const harnessSwitchSheet = lazyPane(
  () => import("@/components/thread/HarnessSwitch").then((module) => module?.HarnessSwitchSheet),
  DIALOG_NAMESPACES.harnessSwitchSheet,
);
const mcpApprovalCard = lazyPane(
  () => import("@/features/mcp/McpApprovalCard").then((module) => module?.McpApprovalCard),
  DIALOG_NAMESPACES.mcpApprovalCard,
);
const phonePanelSheet = lazyPane(
  () => import("@/components/panel/PhonePanelSheet").then((module) => module?.PhonePanelSheet),
  DIALOG_NAMESPACES.phonePanelSheet,
);
const phoneApprovalSheet = lazyPane(
  () => import("@/components/thread/PhoneApproval").then((module) => module?.PhoneApprovalSheet),
  DIALOG_NAMESPACES.phoneApprovalSheet,
);
const rewindDialog = lazyPane(
  () => import("@/components/thread/RewindDialog").then((module) => module?.RewindDialog),
  DIALOG_NAMESPACES.rewindDialog,
);
const renameThreadDialog = lazyPane(
  () =>
    import("@/components/thread/RenameThreadDialog").then((module) => module?.RenameThreadDialog),
  DIALOG_NAMESPACES.renameThreadDialog,
);
const gitActionsDialog = lazyPane(
  () => import("@/components/thread/GitActionsDialog").then((module) => module?.GitActionsDialog),
  DIALOG_NAMESPACES.gitActionsDialog,
);
const createPullRequestDialog = lazyPane(
  () =>
    import("@/components/thread/GitActionsDialog").then(
      (module) => module?.CreatePullRequestDialog,
    ),
  DIALOG_NAMESPACES.createPullRequestDialog,
);
const gitDefaultBranchConfirmDialog = lazyPane(
  () =>
    import("@/components/thread/GitActionsDialog").then(
      (module) => module?.GitDefaultBranchConfirmDialog,
    ),
  DIALOG_NAMESPACES.gitDefaultBranchConfirmDialog,
);
const renameComputerDialog = lazyPane(
  () =>
    import("@/features/remote/RenameComputerDialog").then((module) => module?.RenameComputerDialog),
  DIALOG_NAMESPACES.renameComputerDialog,
);
const promptLinkReview = lazyPane(
  () =>
    import("@/features/promptLinks/PromptLinkReview").then((module) => module?.PromptLinkReview),
  DIALOG_NAMESPACES.promptLinkReview,
);
/** Opened by the notice of a computer that refuses this device. */
export const unsentDialog = lazyPane(
  () => import("@/components/shell/UnsentDialog").then((module) => module?.UnsentDialog),
  DIALOG_NAMESPACES.unsentDialog,
);

/** Opened by the line that says how many conversations could not be read. */
export const unreadableDialog = lazyPane(
  () => import("@/features/threads/UnreadableDialog").then((module) => module?.UnreadableDialog),
  DIALOG_NAMESPACES.unreadableDialog,
);

/** Warms a dialog's code; resolves either way (a failure shows on open, with Retry). */
export const preloadDialogs = {
  commandPalette: () => commandPalette.preload().catch(() => undefined),
  newThread: () => newThreadDialog.preload().catch(() => undefined),
  addProject: () => addProjectDialog.preload().catch(() => undefined),
  phonePanel: () => phonePanelSheet.preload().catch(() => undefined),
};

/**
 * Mounts a lazy modal dialog on first open, keeps it mounted across close so
 * its exit transition and state lifetime run normally, and shows a focus-owning
 * dismissible frame while loading or on load failure. Closing a failed load
 * resets the lazy wrapper and unlatches so reopening tries a fresh import.
 */
export function LazyModalOverlay<P extends object>({
  pane,
  props,
  open,
  title,
  onClose,
}: {
  pane: LazyPane<P>;
  props: P;
  open: boolean;
  title?: string | undefined;
  onClose: () => void;
}) {
  const { t } = useTranslation("common");
  const [mounted, setMounted] = useState(open);
  const [resetKey, setResetKey] = useState(0);
  const opener = useModalOpener(open);

  useEffect(() => {
    if (open) setMounted(true);
  }, [open]);

  if (!mounted) return null;

  const heading = title ?? t("loading");
  const dismissError = () => {
    pane.reset();
    setMounted(false);
    setResetKey((key) => key + 1);
    onClose();
  };

  return (
    <PaneLoadBoundary
      retry={pane.retry}
      resetKey={resetKey}
      failed={(retry, retrying) =>
        open ? (
          <PendingModalFrame title={heading} onClose={dismissError} opener={opener}>
            <ModalLoadFailed retry={retry} retrying={retrying} />
          </PendingModalFrame>
        ) : null
      }
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={pane}
          props={props}
          fallback={
            open ? (
              <PendingModalFrame title={heading} onClose={onClose} opener={opener}>
                <DialogArriving />
              </PendingModalFrame>
            ) : null
          }
        />
      )}
    </PaneLoadBoundary>
  );
}

/** Lazy modal wrapper for overlays that only mount while open (e.g. phone sheets). */
export function LazyTransientOverlay<P extends object>({
  pane,
  props,
  title,
  onClose,
  fallbackBody,
}: {
  pane: LazyPane<P>;
  props: P;
  title?: string | undefined;
  onClose: () => void;
  /**
   * What stands in for the overlay when its code did not load or it failed
   * to draw, inside the same frame. A sheet that must stay usable (a pending
   * approval) passes a plain form here; others get the load-failed note.
   */
  fallbackBody?: ((retry: () => void, retrying: boolean) => ReactNode) | undefined;
}) {
  const { t } = useTranslation("common");
  const heading = title ?? t("loading");
  // Mounted only while open: the opener is whatever had focus when it mounted.
  const [opener] = useState(() => ({
    current:
      typeof document !== "undefined" &&
      document.activeElement instanceof HTMLElement &&
      document.activeElement !== document.body
        ? document.activeElement
        : null,
  }));
  // Unmounting is its close: the timer outlives it on purpose.
  useEffect(() => () => void returnFocusIfLost(opener.current), [opener]);
  const dismissError = () => {
    pane.reset();
    onClose();
  };
  const overlay = (
    <PaneLoadBoundary
      retry={pane.retry}
      failed={(retry, retrying) => (
        <PendingModalFrame title={heading} onClose={dismissError} opener={opener}>
          {fallbackBody ? (
            fallbackBody(retry, retrying)
          ) : (
            <ModalLoadFailed retry={retry} retrying={retrying} />
          )}
        </PendingModalFrame>
      )}
    >
      {(attempt) => (
        <LoadedPane
          key={attempt}
          pane={pane}
          props={props}
          fallback={
            <PendingModalFrame title={heading} onClose={onClose} opener={opener}>
              <DialogArriving />
            </PendingModalFrame>
          }
        />
      )}
    </PaneLoadBoundary>
  );
  if (!fallbackBody) return overlay;
  // A render error (not a missing chunk, which the boundary inside handles)
  // gets the same plain body, so the sheet stays usable.
  return (
    <OverlayDrawBoundary
      fallback={(retry) => (
        <PendingModalFrame title={heading} onClose={onClose} opener={opener}>
          {fallbackBody(retry, false)}
        </PendingModalFrame>
      )}
    >
      {overlay}
    </OverlayDrawBoundary>
  );
}

export function CommandPalette() {
  const open = useApp((state) => state.ui.paletteOpen);
  // Read here, as the palette is asked for: its code may still have to load, and
  // what waits by then lies under the loading frame, read by nobody (ADR-322).
  const [asked, setAsked] = useState<{ open: boolean; seen: ReturnType<typeof approvalOnScreen> }>({
    open: false,
    seen: null,
  });
  if (asked.open !== open) {
    const { route } = getState().ui;
    const seen = open && route.kind === "thread" ? approvalOnScreen(route.threadId) : asked.seen;
    setAsked({ open, seen });
  }
  return (
    <LazyModalOverlay
      pane={commandPalette}
      props={{ seen: asked.seen }}
      open={open}
      onClose={closePalette}
    />
  );
}

export function NewThreadDialog() {
  const { t } = useTranslation("sidebar");
  const open = useApp((state) => state.ui.newThreadChooserOpen);
  return (
    <LazyModalOverlay
      pane={newThreadDialog}
      props={{}}
      open={open}
      title={t("newThread")}
      onClose={closeNewThreadChooser}
    />
  );
}

export function ShortcutsDialog() {
  const open = useApp((state) => state.ui.shortcutsOpen);
  return (
    <LazyModalOverlay pane={shortcutsDialog} props={{}} open={open} onClose={closeShortcuts} />
  );
}

/**
 * The review of a prompt link, and the watch for links while the app runs.
 * Mounted once, outside the layout switch, so a review being read survives
 * the window crossing the phone breakpoint.
 */
export function PromptLinkReview() {
  const open = usePromptLinkOffer() !== null;
  useEffect(() => watchPromptLinks(), []);
  return (
    <RegionBoundary
      region="prompt-link"
      resetKey={open}
      fallback="hidden"
      onFail={() => closePromptLink()}
    >
      <LazyModalOverlay
        pane={promptLinkReview}
        props={{}}
        open={open}
        onClose={() => closePromptLink()}
      />
    </RegionBoundary>
  );
}

export function CustomSnoozeDialog() {
  const open = useCustomSnooze() !== null;
  return (
    <LazyModalOverlay
      pane={customSnoozeDialog}
      props={{}}
      open={open}
      onClose={closeCustomSnooze}
    />
  );
}

export function ThreadArrangementSheet() {
  const open = useArrangeOpen();
  return (
    <LazyModalOverlay pane={threadArrangementSheet} props={{}} open={open} onClose={closeArrange} />
  );
}

export function UnpinConfirmDialog() {
  const open = useApp((state) => state.ui.unpinConfirm !== null);
  return (
    <LazyModalOverlay
      pane={unpinConfirmDialog}
      props={{}}
      open={open}
      onClose={() => setUi({ unpinConfirm: null })}
    />
  );
}

export function LinkPullRequestDialog(props: ComponentProps<typeof linkPullRequestDialog.current>) {
  return (
    <LazyModalOverlay
      pane={linkPullRequestDialog}
      props={props}
      open={props.open}
      onClose={props.onClose}
    />
  );
}

export function GuestShareDialog() {
  const open = useGuest().dialogThreadId !== null;
  return (
    <LazyModalOverlay pane={guestShareDialog} props={{}} open={open} onClose={closeGuestShare} />
  );
}

/**
 * Stays unmounted until opened, then remains mounted across close and layout
 * breakpoint changes so close cleanup (`cloneDialogShown(false)`,
 * `detachImport()`) and in-flight work follow ADR-134 rule 4. The loading
 * and failed frames close through `closeAddProject` like the dialog itself,
 * so a new thread or capture waiting on this opening hears that it closed
 * (ADR-154).
 */
export function AddProjectDialog() {
  const open = useApp((state) => state.ui.addProjectOpen);
  return (
    <LazyModalOverlay pane={addProjectDialog} props={{}} open={open} onClose={closeAddProject} />
  );
}

/**
 * Connects the desktop update store at startup, and loads the restart
 * confirmation dialog only when a downloaded update asks to restart.
 */
export function AppUpdateRestartDialog() {
  useEffect(() => {
    void startAppUpdates();
  }, []);
  const confirming = useAppUpdate((view) => view.confirming);
  const version = useAppUpdate((view) => view.update?.downloadedVersion ?? null);
  const open = confirming && version !== null;
  return (
    <LazyModalOverlay
      pane={appUpdateRestartDialog}
      props={{}}
      open={open}
      onClose={() => setRestartConfirming(false)}
    />
  );
}

/** Listens for the palette's harness-switch event and loads the sheet on demand. */
export function HarnessSwitchCommand() {
  const threads = useApp((state) => state.threads);
  const selectedThreadId = useApp((state) => state.ui.selectedThreadId);
  const thread = activeThread(threads, selectedThreadId);
  if (!thread) return null;
  // The sheet closes with its thread: it never moves the next one.
  return <HarnessSwitchFor key={threadKey(thread.thread_id, thread.host)} thread={thread} />;
}

function HarnessSwitchFor({ thread }: { thread: ThreadSummary }) {
  const [open, setOpen] = useState(false);

  useEffect(() => {
    const handler = () => setOpen(true);
    window.addEventListener("rein:switch-harness", handler);
    return () => window.removeEventListener("rein:switch-harness", handler);
  }, []);

  if (!open) return null;
  return (
    <RegionBoundary region="harness-switch-sheet" fallback="hidden" onFail={() => setOpen(false)}>
      <LazyTransientOverlay
        pane={harnessSwitchSheet}
        props={{ summary: thread, onClose: () => setOpen(false) }}
        onClose={() => setOpen(false)}
      />
    </RegionBoundary>
  );
}

export function McpApprovalCard() {
  const { t } = useTranslation(["common", "shell"]);
  const { shown } = useMcpApprovalCards();
  if (shown.length === 0) return null;
  return (
    <PaneLoadBoundary
      retry={mcpApprovalCard.retry}
      failed={(retry, retrying) => (
        <section className="q-ask q-ask-app" role="alert">
          <span className="text-xs text-muted-foreground">{t("paneLoadFailed.title")}</span>
          <button
            type="button"
            className="q-btn ghost sm"
            onClick={() => {
              for (const approval of shown) foldMcpApproval(approval.approval_id);
            }}
          >
            {t("shell:mcp.later")}
          </button>
          <button type="button" className="q-btn primary sm" onClick={retry} disabled={retrying}>
            {t("retry")}
          </button>
        </section>
      )}
    >
      {(attempt) => <LoadedPane key={attempt} pane={mcpApprovalCard} props={{}} fallback={null} />}
    </PaneLoadBoundary>
  );
}

export function PhonePanelSheet(props: ComponentProps<typeof phonePanelSheet.current>) {
  return <LazyTransientOverlay pane={phonePanelSheet} props={props} onClose={props.onClose} />;
}

/**
 * The phone's approval sheet. `fallbackBody` is a plain answer form from the
 * thread's own chunk, so a pending approval can be answered even when the
 * sheet's code does not load or the sheet fails to draw.
 */
export function PhoneApprovalSheet({
  fallbackBody,
  ...props
}: ComponentProps<typeof phoneApprovalSheet.current> & {
  fallbackBody?: (retry: () => void, retrying: boolean) => ReactNode;
}) {
  const { t } = useTranslation("threadShell");
  return (
    <LazyTransientOverlay
      pane={phoneApprovalSheet}
      title={t("approval.label")}
      props={props}
      onClose={props.onClose}
      fallbackBody={fallbackBody}
    />
  );
}

type DrawProps = { fallback: (retry: () => void) => ReactNode; children: ReactNode };
type DrawState = { error: Error | null; attempt: number };

/** Catches an overlay that failed to draw and shows its plain body; Retry draws it again. */
class OverlayDrawBoundary extends Component<DrawProps, DrawState> {
  override state: DrawState = { error: null, attempt: 0 };

  static getDerivedStateFromError(error: unknown): Partial<DrawState> {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    noteRenderCrash();
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error("An overlay failed to draw", error, info.componentStack);
  }

  private readonly retry = () =>
    this.setState((state) => ({ error: null, attempt: state.attempt + 1 }));

  override render(): ReactNode {
    if (this.state.error) return this.props.fallback(this.retry);
    return <Fragment key={this.state.attempt}>{this.props.children}</Fragment>;
  }
}

export function RewindDialog(props: ComponentProps<typeof rewindDialog.current>) {
  return (
    <LazyModalOverlay
      pane={rewindDialog}
      props={props}
      open={props.open}
      onClose={() => props.onOpenChange(false)}
    />
  );
}

export function RenameThreadDialog(props: ComponentProps<typeof renameThreadDialog.current>) {
  return (
    <LazyModalOverlay
      pane={renameThreadDialog}
      props={props}
      open={props.open}
      onClose={() => props.onOpenChange(false)}
    />
  );
}

export function GitActionsDialog(props: ComponentProps<typeof gitActionsDialog.current>) {
  return (
    <LazyModalOverlay
      pane={gitActionsDialog}
      props={props}
      open={props.open}
      onClose={() => props.onOpenChange(false)}
    />
  );
}

export function CreatePullRequestDialog(
  props: ComponentProps<typeof createPullRequestDialog.current>,
) {
  return (
    <LazyModalOverlay
      pane={createPullRequestDialog}
      props={props}
      open={props.open}
      onClose={() => props.onOpenChange(false)}
    />
  );
}

export function GitDefaultBranchConfirmDialog(
  props: ComponentProps<typeof gitDefaultBranchConfirmDialog.current>,
) {
  return (
    <LazyModalOverlay
      pane={gitDefaultBranchConfirmDialog}
      props={props}
      open={props.open}
      onClose={props.onCancel}
    />
  );
}

export function RenameComputerDialog(props: ComponentProps<typeof renameComputerDialog.current>) {
  return (
    <LazyModalOverlay
      pane={renameComputerDialog}
      props={props}
      open={props.target !== null}
      onClose={props.onClose}
    />
  );
}
