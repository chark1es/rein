import { PackageOpenIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { MenuItem } from "@/components/ui/menu";
import { useSetupHeld } from "./missingWorktree";
import { askToRunSetup, runSetup, useSetupAsked, useSetupRunning } from "./worktreeSetup";

/**
 * **Run setup…** in the thread menu, while the thread's worktree holds a
 * fork's code whose hooks, submodules and project setup have not run
 * (ADR-266).
 */
export function RunSetupItem({ threadId }: { threadId: string }) {
  const { t } = useTranslation("thread");
  const held = useSetupHeld(threadId);
  const running = useSetupRunning(threadId);
  if (!held) return null;
  return (
    <MenuItem
      icon={<PackageOpenIcon />}
      disabled={running}
      description={t("worktreeSetup.held")}
      onSelect={() => askToRunSetup(threadId)}
    >
      {running ? t("worktreeSetup.running") : t("worktreeSetup.menu")}
    </MenuItem>
  );
}

/** The question before it runs: it is somebody else's code. */
export function RunSetupDialog({ threadId }: { threadId: string }) {
  const { t } = useTranslation("thread");
  const open = useSetupAsked(threadId);
  return (
    <ConfirmDialog
      open={open}
      tone="default"
      title={t("worktreeSetup.title")}
      description={t("worktreeSetup.body")}
      confirmLabel={t("worktreeSetup.run")}
      onOpenChange={(next) => {
        if (!next) askToRunSetup(null);
      }}
      onConfirm={() => void runSetup(threadId)}
    />
  );
}
