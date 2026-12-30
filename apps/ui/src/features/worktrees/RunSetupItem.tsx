import { PackageOpenIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { MenuItem } from "@/components/ui/menu";
import { useSetupHeld } from "./missingWorktree";
import { askToRunSetup, useSetupRunning } from "./worktreeSetup";

/**
 * **Run setup…** in the thread menu, while the thread's worktree holds a
 * fork's code whose hooks, submodules and project setup have not run
 * (ADR-266).
 */
export function RunSetupItem({ threadId }: { threadId: string }) {
  const { t } = useTranslation("threadShell");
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
