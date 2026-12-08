import { ArrowDownToLineIcon, CircleAlertIcon } from "lucide-react";
import { type CSSProperties, useEffect } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Popover } from "@/components/common/Popover";
import { formatNumber } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";

import { canCheck, type UpdatePill, updatePill } from "./appUpdateLogic";
import {
  checkForAppUpdates,
  downloadAppUpdate,
  installAppUpdate,
  requestAppRestart,
  setRestartConfirming,
  startAppUpdates,
  useAppUpdate,
} from "./appUpdateStore";

/**
 * The desktop update capsule at the bottom of the sidebar.
 *
 * It appears only while there is something to watch or do: a download in
 * progress, a downloaded release waiting for a restart, or a failure to retry
 * (including an update the last restart did not install).
 * Quiet on purpose; the accent is reserved for "Restart to update", the one
 * action that is the person's to take. Web and mobile never render it.
 */
export function SidebarUpdatePill() {
  const supported = useAppUpdate((view) => view.supported);
  const update = useAppUpdate((view) => view.update);
  const pending = useAppUpdate((view) => view.pending);
  const held = useAppUpdate((view) => view.restartHeld);
  if (!supported) return null;
  const pill = updatePill(update, pending);
  if (pill.kind === "hidden") return null;
  return (
    <PillBody
      pill={pill}
      notes={update?.releaseNotes ?? null}
      checkable={canCheck(update, pending)}
      held={held}
    />
  );
}

function PillBody({
  pill,
  notes,
  checkable,
  held,
}: {
  pill: Exclude<UpdatePill, { kind: "hidden" }>;
  notes: string | null;
  /** Whether a check can start now (the retry for `not-applied`). */
  checkable: boolean;
  /** "Update all" runs: the restart waits for it (ADR-095). */
  held: boolean;
}) {
  const { t } = useTranslation(["shell", "common"]);

  if (pill.kind === "downloading") {
    const percent =
      pill.percent === null ? null : formatNumber(pill.percent / 100, { style: "percent" });
    return (
      <div className="q-upd" role="status" aria-live="polite">
        <span className="q-upd-ic">
          <ArrowDownToLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
        <span className="q-upd-tx">
          {percent === null ? t("update.downloading") : t("update.downloadingPercent", { percent })}
        </span>
        {pill.percent === null ? null : (
          <span className="q-upd-bar" aria-hidden>
            <span
              className="q-upd-fill"
              style={
                {
                  "--upd-fill": `${Math.min(100, Math.max(0, pill.percent))}%`,
                } as CSSProperties
              }
            />
          </span>
        )}
      </div>
    );
  }

  if (pill.kind === "restarting") {
    return (
      <div className="q-upd" role="status" aria-live="polite">
        <span className="q-upd-tx">{t("update.restarting")}</span>
      </div>
    );
  }

  const failed =
    pill.kind === "download-failed" ||
    pill.kind === "install-failed" ||
    pill.kind === "not-applied";
  const restartable = pill.kind === "ready" || pill.kind === "install-failed";
  const label =
    restartable && held
      ? t("update.othersFirst")
      : pill.kind === "ready"
        ? pill.notApplied
          ? t("update.notApplied", { version: pill.version })
          : t("update.ready", { version: pill.version })
        : pill.kind === "available"
          ? t("update.available", { version: pill.version })
          : pill.kind === "download-failed"
            ? t("update.downloadFailed", { version: pill.version })
            : pill.kind === "not-applied"
              ? t("update.notApplied", { version: pill.version })
              : t("update.installFailed", { version: pill.version });

  return (
    <div className="q-upd" role="status" aria-live="polite">
      {failed ? (
        <span className="q-upd-ic">
          <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
      ) : null}
      {notes && (pill.kind === "ready" || pill.kind === "available") ? (
        <Popover
          label={t("update.notesTitle", { version: pill.version })}
          placement="above"
          width={300}
          triggerClassName="q-upd-tx q-upd-notes"
          trigger={() => label}
        >
          {() => (
            <div className="q-upd-pop">
              <div className="q-upd-pop-h">{t("update.notesTitle", { version: pill.version })}</div>
              <div className="q-upd-pop-b">{notes}</div>
            </div>
          )}
        </Popover>
      ) : (
        <span className="q-upd-tx">{label}</span>
      )}
      {restartable ? (
        <button
          type="button"
          className="q-btn primary q-upd-btn"
          disabled={held}
          onClick={requestAppRestart}
        >
          {pill.kind === "ready" ? t("update.restart") : t("common:tryAgain")}
        </button>
      ) : pill.kind === "not-applied" ? (
        // Checks again; the download that follows ends in "Restart to update".
        <button
          type="button"
          className="q-btn secondary q-upd-btn"
          disabled={!checkable}
          onClick={() => void checkForAppUpdates()}
        >
          {t("common:tryAgain")}
        </button>
      ) : (
        <button
          type="button"
          className="q-btn secondary q-upd-btn"
          onClick={() => void downloadAppUpdate()}
        >
          {pill.kind === "available" ? t("update.download") : t("common:retry")}
        </button>
      )}
    </div>
  );
}

/**
 * Asks before restarting while turns are running on this computer (or when
 * that is unknown), since the restart stops the local daemon and every turn
 * with it. Mounted once by the app shell, which also
 * connects the update store to the desktop shell.
 */
export function AppUpdateRestartDialog() {
  const { t } = useTranslation("shell");
  useEffect(() => {
    void startAppUpdates();
  }, []);
  const confirming = useAppUpdate((view) => view.confirming);
  const count = useAppUpdate((view) => view.runningCount);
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
        count === null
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
