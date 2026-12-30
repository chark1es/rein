import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { gitActionsApi } from "@/features/git-actions/store";
import { joinSentences } from "@/lib/i18n/sentences";
import { summaryOf, useApp } from "@/lib/store/appStore";
import { stableThreadId } from "@/lib/store/machines";
import { askToRunSetup, runSetup, type SetupAsked } from "./worktreeSetup";

/**
 * The question before it runs: it is somebody else's code. The shell mounts
 * it once, since a thread's row asks as well, with no pane of that thread open.
 */
export function RunSetupDialog({ asked }: { asked: SetupAsked }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const { threadId, machine } = asked;
  const title = useApp((state) => summaryOf(stableThreadId(threadId, machine), state)?.title);
  return (
    <ConfirmDialog
      open
      tone="default"
      title={t("threadShell:worktreeSetup.title")}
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
