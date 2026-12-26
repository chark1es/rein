import { PackageOpenIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { MenuItem } from "@/components/ui/menu";
import { gitActionsApi } from "@/features/git-actions/store";
import { joinSentences } from "@/lib/i18n/sentences";
import { summaryOf, useApp } from "@/lib/store/appStore";
import { stableThreadId } from "@/lib/store/machines";
import { useSetupHeld } from "./missingWorktree";
import { askToRunSetup, runSetup, type SetupAsked, useSetupRunning } from "./worktreeSetup";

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

/**
 * The question before it runs: it is somebody else's code. The shell mounts
 * it once, since a thread's row asks as well, with no pane of that thread open.
 */
export function RunSetupDialog({ asked }: { asked: SetupAsked }) {
  const { t } = useTranslation("thread");
  const { threadId, machine } = asked;
  const title = useApp((state) => summaryOf(stableThreadId(threadId, machine), state)?.title);
  return (
    <ConfirmDialog
      open
      tone="default"
      title={t("worktreeSetup.title")}
      description={joinSentences([
        title ? t("worktreeSetup.about", { title }) : null,
        t("worktreeSetup.body"),
      ])}
      confirmLabel={t("worktreeSetup.run")}
      onOpenChange={(next) => {
        if (!next) askToRunSetup(null);
      }}
      onConfirm={() => void runSetup(threadId, gitActionsApi(machine))}
    />
  );
}
