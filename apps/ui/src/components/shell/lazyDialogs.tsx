import { type ComponentProps, Suspense, useEffect, useState } from "react";

import { type LazyPane, lazyPane, PaneLoadBoundary } from "@/components/shell/lazyPanes";
import { useGuest } from "@/features/guest/guestStore";
import { pendingMcpApprovals, useMcp } from "@/features/mcp/store";
import { useArrangeOpen } from "@/features/threads/arrange";
import { useCustomSnooze } from "@/features/threads/customSnooze";
import { startAppUpdates, useAppUpdate } from "@/features/updates/appUpdateStore";
import { useApp } from "@/lib/store/appStore";
import { activeThread } from "@/lib/thread-selection";

/*
 * Dialogs, sheets and overlays that are never open on first paint. Each
 * wrapper subscribes only to the state that opens it, returning `null` while
 * closed so its module (and its `@ui-sdk` primitives) stay out of the startup
 * bundle.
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
  commandPalette: commandPalette.preload,
  newThread: newThreadDialog.preload,
  addProject: addProjectDialog.preload,
  phonePanel: phonePanelSheet.preload,
};

function LazyOverlay<P extends object>({ pane, props }: { pane: LazyPane<P>; props: P }) {
  return (
    <PaneLoadBoundary retry={pane.retry} failed={() => null}>
      {(attempt) => (
        <Suspense key={attempt} fallback={null}>
          <pane.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function CommandPalette() {
  const open = useApp((state) => state.ui.paletteOpen);
  if (!open) return null;
  return <LazyOverlay pane={commandPalette} props={{}} />;
}

export function NewThreadDialog() {
  const open = useApp((state) => state.ui.newThreadChooserOpen);
  if (!open) return null;
  return <LazyOverlay pane={newThreadDialog} props={{}} />;
}

export function ShortcutsDialog() {
  const open = useApp((state) => state.ui.shortcutsOpen);
  if (!open) return null;
  return <LazyOverlay pane={shortcutsDialog} props={{}} />;
}

export function CustomSnoozeDialog() {
  const threadIds = useCustomSnooze();
  if (!threadIds) return null;
  return <LazyOverlay pane={customSnoozeDialog} props={{}} />;
}

export function ThreadArrangementSheet() {
  const open = useArrangeOpen();
  if (!open) return null;
  return <LazyOverlay pane={threadArrangementSheet} props={{}} />;
}

export function UnpinConfirmDialog() {
  const open = useApp((state) => state.ui.unpinConfirm !== null);
  if (!open) return null;
  return <LazyOverlay pane={unpinConfirmDialog} props={{}} />;
}

export function LinkPullRequestDialog(props: ComponentProps<typeof linkPullRequestDialog.current>) {
  if (!props.open) return null;
  return <LazyOverlay pane={linkPullRequestDialog} props={props} />;
}

export function GuestShareDialog() {
  const open = useGuest().dialogThreadId !== null;
  if (!open) return null;
  return <LazyOverlay pane={guestShareDialog} props={{}} />;
}

/**
 * Stays unmounted until opened, then remains mounted across close and layout
 * breakpoint changes so close cleanup (`cloneDialogShown(false)`,
 * `detachImport()`) and in-flight work follow ADR-134 rule 4.
 */
export function AddProjectDialog() {
  const open = useApp((state) => state.ui.addProjectOpen);
  const [mounted, setMounted] = useState(open);
  useEffect(() => {
    if (open) setMounted(true);
  }, [open]);
  if (!mounted) return null;
  return <LazyOverlay pane={addProjectDialog} props={{}} />;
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
  if (!confirming || !version) return null;
  return <LazyOverlay pane={appUpdateRestartDialog} props={{}} />;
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
    <LazyOverlay
      pane={harnessSwitchSheet}
      props={{ summary: thread, onClose: () => setOpen(false) }}
    />
  );
}

export function McpApprovalCard() {
  const approvals = useMcp((state) => state.approvals);
  if (pendingMcpApprovals(approvals).length === 0) return null;
  return <LazyOverlay pane={mcpApprovalCard} props={{}} />;
}

export function PhonePanelSheet(props: ComponentProps<typeof phonePanelSheet.current>) {
  return <LazyOverlay pane={phonePanelSheet} props={props} />;
}

export function PhoneApprovalSheet(props: ComponentProps<typeof phoneApprovalSheet.current>) {
  return <LazyOverlay pane={phoneApprovalSheet} props={props} />;
}

export function RewindDialog(props: ComponentProps<typeof rewindDialog.current>) {
  if (!props.open) return null;
  return <LazyOverlay pane={rewindDialog} props={props} />;
}

export function RenameThreadDialog(props: ComponentProps<typeof renameThreadDialog.current>) {
  if (!props.open) return null;
  return <LazyOverlay pane={renameThreadDialog} props={props} />;
}

export function GitActionsDialog(props: ComponentProps<typeof gitActionsDialog.current>) {
  if (!props.open) return null;
  return <LazyOverlay pane={gitActionsDialog} props={props} />;
}

export function CreatePullRequestDialog(
  props: ComponentProps<typeof createPullRequestDialog.current>,
) {
  if (!props.open) return null;
  return <LazyOverlay pane={createPullRequestDialog} props={props} />;
}

export function GitDefaultBranchConfirmDialog(
  props: ComponentProps<typeof gitDefaultBranchConfirmDialog.current>,
) {
  if (!props.open) return null;
  return <LazyOverlay pane={gitDefaultBranchConfirmDialog} props={props} />;
}

export function RenameComputerDialog(props: ComponentProps<typeof renameComputerDialog.current>) {
  if (!props.target) return null;
  return <LazyOverlay pane={renameComputerDialog} props={props} />;
}
