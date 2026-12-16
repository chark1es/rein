import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { useApp } from "@/lib/store/appStore";
import { installAppUpdate, setRestartConfirming, useAppUpdate } from "./appUpdateStore";

/**
 * Asks before restarting while turns are running on this computer (or when
 * that is unknown), since the restart stops the local daemon and every turn
 * with it.
 */
export function AppUpdateRestartDialog() {
  const { t } = useTranslation("shell");
  const confirming = useAppUpdate((view) => view.confirming);
  const count = useAppUpdate((view) => view.runningCount);
  const installs = useAppUpdate((view) => view.runningInstalls);
  const version = useAppUpdate((view) => view.update?.downloadedVersion ?? null);
  // The count comes from this computer's daemon, which then also says
  // whether its turns pause and continue rather than stop (ADR-117).
  const continues = useApp((state) => state.continueAfterRestart === true);
  if (!version) return null;
  return (
    <ConfirmDialog
      open={confirming}
      title={t("update.confirmTitle")}
      description={
        // No turn runs, but an agent install does (ADR-161): it stops too.
        installs > 0
          ? t("update.confirmBodyInstalls", { count: installs, version })
          : count === null
            ? t("update.confirmBodyUnknown", { version })
            : continues
              ? t("update.confirmBodyContinue", { count, version })
              : t("update.confirmBody", { count, version })
      }
      confirmLabel={t("update.confirmAction")}
      onOpenChange={setRestartConfirming}
      onConfirm={() => void installAppUpdate()}
    />
  );
}
