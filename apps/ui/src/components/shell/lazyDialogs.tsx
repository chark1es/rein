import { type ComponentProps, Suspense, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  DialogArriving,
  type LazyPane,
  lazyPane,
  PaneLoadBoundary,
} from "@/components/shell/lazyPanes";
import { ModalLoadFailed, PendingModalFrame } from "@/components/shell/PendingModalFrame";
import { closeGuestShare, useGuest } from "@/features/guest/guestStore";
import { pendingMcpApprovals, useMcp } from "@/features/mcp/store";
import { closeArrange, useArrangeOpen } from "@/features/threads/arrange";
import { closeCustomSnooze, useCustomSnooze } from "@/features/threads/customSnooze";
import {
  setRestartConfirming,
  startAppUpdates,
  useAppUpdate,
} from "@/features/updates/appUpdateStore";
import {
  closeNewThreadChooser,
  closePalette,
  closeShortcuts,
  setUi,
  useApp,
} from "@/lib/store/appStore";
import { activeThread } from "@/lib/thread-selection";

/*
 * Dialogs, sheets and overlays that are never open on first paint. Each
 * wrapper subscribes only to the state that opens it, stays unmounted until
 * opened for the first time, then remains mounted across close so exit
 * transitions (`data-ending-style`) and dialog state lifetimes match the
 * eager mounts. While a chunk is arriving or if it fails, a lightweight
 * accessible frame owns focus, handles Escape/Close, and offers Retry without
 * caching a rejected import.
 */

const commandPalette = lazyPane(
  () => import("@/components/dialogs/CommandPalette").then((module) => module?.CommandPalette),
  ["commands", "dialogs", "settings"],
);
const newThreadDialog = lazyPane(
  () => import("@/components/dialogs/NewThreadDialog").then((module) => module?.NewThreadDialog),
  ["dialogs", "commands"],
);
const shortcutsDialog = lazyPane(
  () => import("@/components/dialogs/ShortcutsDialog").then((module) => module?.ShortcutsDialog),
  ["commands", "settings"],
);
const customSnoozeDialog = lazyPane(
  () =>
    import("@/components/inbox/CustomSnoozeDialog").then((module) => module?.CustomSnoozeDialog),
  ["dialogs"],
);
const threadArrangementSheet = lazyPane(
  () =>
    import("@/components/inbox/ThreadArrangementSheet").then(
      (module) => module?.ThreadArrangementSheet,
    ),
  ["dialogs"],
);
const unpinConfirmDialog = lazyPane(() =>
  import("@/components/inbox/UnpinConfirmDialog").then((module) => module?.UnpinConfirmDialog),
);
const linkPullRequestDialog = lazyPane(
  () =>
    import("@/features/forge/LinkPullRequestDialog").then(
      (module) => module?.LinkPullRequestDialog,
    ),
  ["pullRequests", "dialogs"],
);
const guestShareDialog = lazyPane(
  () => import("@/features/guest/GuestShareDialog").then((module) => module?.GuestShareDialog),
  ["dialogs"],
);
const addProjectDialog = lazyPane(
  () => import("@/features/projects/AddProjectDialog").then((module) => module?.AddProjectDialog),
  ["dialogs"],
);
const appUpdateRestartDialog = lazyPane(() =>
  import("@/features/updates/AppUpdateRestartDialog").then(
    (module) => module?.AppUpdateRestartDialog,
  ),
);
const harnessSwitchSheet = lazyPane(
  () => import("@/components/thread/HarnessSwitch").then((module) => module?.HarnessSwitchSheet),
  ["dialogs", "composer"],
);
const mcpApprovalCard = lazyPane(
  () => import("@/features/mcp/McpApprovalCard").then((module) => module?.McpApprovalCard),
  ["library"],
);
const phonePanelSheet = lazyPane(
  () => import("@/components/panel/PhonePanelSheet").then((module) => module?.PhonePanelSheet),
  ["ide", "preview", "dialogs"],
);
const phoneApprovalSheet = lazyPane(() =>
  import("@/components/thread/PhoneApproval").then((module) => module?.PhoneApprovalSheet),
);
const rewindDialog = lazyPane(
  () => import("@/components/thread/RewindDialog").then((module) => module?.RewindDialog),
  ["dialogs"],
);
const renameThreadDialog = lazyPane(
  () =>
    import("@/components/thread/RenameThreadDialog").then((module) => module?.RenameThreadDialog),
  ["dialogs"],
);
const gitActionsDialog = lazyPane(
  () => import("@/components/thread/GitActionsDialog").then((module) => module?.GitActionsDialog),
  ["dialogs", "pullRequests"],
);
const createPullRequestDialog = lazyPane(
  () =>
    import("@/components/thread/GitActionsDialog").then(
      (module) => module?.CreatePullRequestDialog,
    ),
  ["dialogs", "pullRequests"],
);
const gitDefaultBranchConfirmDialog = lazyPane(
  () =>
    import("@/components/thread/GitActionsDialog").then(
      (module) => module?.GitDefaultBranchConfirmDialog,
    ),
  ["dialogs"],
);
const renameComputerDialog = lazyPane(
  () =>
    import("@/features/remote/RenameComputerDialog").then((module) => module?.RenameComputerDialog),
  ["settings", "dialogs"],
);

export const preloadDialogs = {
  commandPalette: () => {
    void commandPalette.preload().catch(() => undefined);
  },
  newThread: () => {
    void newThreadDialog.preload().catch(() => undefined);
  },
  addProject: () => {
    void addProjectDialog.preload().catch(() => undefined);
  },
  phonePanel: () => {
    void phonePanelSheet.preload().catch(() => undefined);
  },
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
          <PendingModalFrame title={heading} onClose={dismissError}>
            <ModalLoadFailed retry={retry} retrying={retrying} onClose={dismissError} />
          </PendingModalFrame>
        ) : null
      }
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={
            open ? (
              <PendingModalFrame title={heading} onClose={onClose}>
                <DialogArriving />
              </PendingModalFrame>
            ) : null
          }
        >
          <pane.current {...props} />
        </Suspense>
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
}: {
  pane: LazyPane<P>;
  props: P;
  title?: string | undefined;
  onClose: () => void;
}) {
  const { t } = useTranslation("common");
  const heading = title ?? t("loading");
  const dismissError = () => {
    pane.reset();
    onClose();
  };
  return (
    <PaneLoadBoundary
      retry={pane.retry}
      failed={(retry, retrying) => (
        <PendingModalFrame title={heading} onClose={dismissError}>
          <ModalLoadFailed retry={retry} retrying={retrying} onClose={dismissError} />
        </PendingModalFrame>
      )}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={
            <PendingModalFrame title={heading} onClose={onClose}>
              <DialogArriving />
            </PendingModalFrame>
          }
        >
          <pane.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function CommandPalette() {
  const open = useApp((state) => state.ui.paletteOpen);
  return <LazyModalOverlay pane={commandPalette} props={{}} open={open} onClose={closePalette} />;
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
 * `detachImport()`) and in-flight work follow ADR-134 rule 4.
 */
export function AddProjectDialog() {
  const open = useApp((state) => state.ui.addProjectOpen);
  return (
    <LazyModalOverlay
      pane={addProjectDialog}
      props={{}}
      open={open}
      onClose={() => setUi({ addProjectOpen: false })}
    />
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
  const [open, setOpen] = useState(false);
  const thread = activeThread(threads, selectedThreadId);

  useEffect(() => {
    const handler = () => setOpen(true);
    window.addEventListener("rein:switch-harness", handler);
    return () => window.removeEventListener("rein:switch-harness", handler);
  }, []);

  if (!open || !thread) return null;
  return (
    <LazyTransientOverlay
      pane={harnessSwitchSheet}
      props={{ summary: thread, onClose: () => setOpen(false) }}
      onClose={() => setOpen(false)}
    />
  );
}

export function McpApprovalCard() {
  const { t } = useTranslation("common");
  const approvals = useMcp((state) => state.approvals);
  if (pendingMcpApprovals(approvals).length === 0) return null;
  return (
    <PaneLoadBoundary
      retry={mcpApprovalCard.retry}
      failed={(retry, retrying) => (
        <section className="q-ask" role="alert">
          <span className="text-xs text-muted-foreground">{t("paneLoadFailed.title")}</span>
          <button type="button" className="q-btn primary sm" onClick={retry} disabled={retrying}>
            {t("retry")}
          </button>
        </section>
      )}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={null}>
          <mcpApprovalCard.current />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function PhonePanelSheet(props: ComponentProps<typeof phonePanelSheet.current>) {
  return <LazyTransientOverlay pane={phonePanelSheet} props={props} onClose={props.onClose} />;
}

export function PhoneApprovalSheet(props: ComponentProps<typeof phoneApprovalSheet.current>) {
  return <LazyTransientOverlay pane={phoneApprovalSheet} props={props} onClose={props.onClose} />;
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
