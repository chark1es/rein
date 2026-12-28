import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { useApp } from "@/lib/store/appStore";
import { installAppUpdate, setRestartConfirming, useAppUpdate } from "./appUpdateStore";

/**
 * Asks before restarting while turns or agent installs are running on this
 * computer (or when that is unknown), since the restart stops the local
 * daemon and everything it runs. It names both: a turn may pause and
 * continue, an install stops halfway and does not resume (ADR-161).
 */
export function AppUpdateRestartDialog() {
  const { t, i18n } = useTranslation("shell");
  const confirming = useAppUpdate((view) => view.confirming);
  const count = useAppUpdate((view) => view.runningCount);
  const installs = useAppUpdate((view) => view.runningInstalls);
  const terminals = useAppUpdate((view) => view.openTerminals);
  const version = useAppUpdate((view) => view.update?.downloadedVersion ?? null);
  // The count comes from this computer's daemon, which then also says
  // whether its turns pause and continue rather than stop (ADR-117).
  const continues = useApp((state) => state.continueAfterRestart === true);
  if (!version) return null;
  let description: string;
  // Japanese and Chinese run sentences together without a space.
  const gap = /^(ja|zh)/.test(i18n.resolvedLanguage ?? i18n.language) ? "" : " ";
  if (count === 0 && installs === 0 && terminals > 0) {
    description = t("update.confirmBodyTerminals", { count: terminals, version });
  } else if (count === 0 && installs !== null && installs > 0) {
    // No turn runs, but an agent install does: it stops too.
    description = t("update.confirmBodyInstalls", { count: installs, version });
  } else {
    const turns =
      count === null || count === 0
        ? t("update.confirmBodyUnknown", { version })
        : continues
          ? t("update.confirmBodyContinue", { count, version })
          : t("update.confirmBody", { count, version });
    const alsoInstalls =
      installs === null
        ? t("update.confirmMaybeInstalls")
        : installs > 0
          ? t("update.confirmAlsoInstalls", { count: installs })
          : null;
    description = alsoInstalls ? `${turns}${gap}${alsoInstalls}` : turns;
  }
  if (terminals > 0 && !(count === 0 && installs === 0)) {
    description += `${gap}${t("update.confirmAlsoTerminals", { count: terminals })}`;
  }
  return (
    <ConfirmDialog
      open={confirming}
      title={t("update.confirmTitle")}
      description={description}
      confirmLabel={t("update.confirmAction")}
      onOpenChange={setRestartConfirming}
      onConfirm={() => void installAppUpdate()}
    />
  );
}
