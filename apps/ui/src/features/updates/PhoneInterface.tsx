import { useTranslation } from "react-i18next";

import { formatDateTime, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { type OtaStatus, shortBundleId } from "@/lib/platform/phoneOta";

import { applyPhoneOta, checkPhoneOta, type PhoneOtaView, usePhoneOta } from "./phoneOtaStore";

/** Which interface this start runs: built in, or a downloaded update. */
export function interfaceLabel(status: OtaStatus): string {
  const t = i18n.t.bind(i18n);
  if (status.source !== "ota" || !status.activeId) return t("settings:about.ota.builtIn");
  const date =
    status.activeCreatedAt === null
      ? ""
      : formatDateTime(status.activeCreatedAt * 1000, { dateStyle: "medium" });
  return date
    ? t("settings:about.ota.update", { id: shortBundleId(status.activeId), date })
    : t("settings:about.ota.updateNoDate", { id: shortBundleId(status.activeId) });
}

/** The one calm line under "Interface". */
export function interfaceStatusLine(view: PhoneOtaView, now = Date.now()): string {
  const t = i18n.t.bind(i18n);
  const { status, pending, outcome } = view;
  if (!status) return "";
  if (pending === "apply") return t("settings:about.ota.restarting");
  if (pending === "check" || status.checking) return t("common:checking");
  if (status.pending) return t("settings:about.ota.ready");
  if (status.rolledBack) return t("settings:about.ota.rolledBack");
  if (outcome === "failed" || (outcome === null && status.lastError)) {
    return t("settings:about.ota.failed");
  }
  if (outcome === "upToDate" || outcome === "skipped") return t("settings:about.upToDate");
  if (status.lastCheckAt !== null) {
    if (now - status.lastCheckAt < 60_000) return t("settings:about.ota.checkedJustNow");
    return t("settings:about.ota.checked", { when: formatRelativeTime(status.lastCheckAt, now) });
  }
  return t("settings:about.notChecked");
}

/**
 * Settings → About on the phone: the app version and the interface it runs,
 * with a manual check and, once an update is downloaded, Restart (ADR-120).
 * Shown only on a phone build with interface updates turned on.
 */
export function PhoneInterfaceRows() {
  const { t } = useTranslation(["settings", "common"]);
  const view = usePhoneOta((value) => value);
  const status = view.status;
  if (!status?.enabled) return null;

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("about.version")}</div>
        </div>
        <div className="ctl">
          <span className="q-num q-muted">{status.appVersion}</span>
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("about.ota.interface")}</div>
          <div className="s" role="status" aria-live="polite">
            {interfaceStatusLine(view)}
          </div>
        </div>
        <div className="ctl">
          <span className="q-muted">{interfaceLabel(status)}</span>
          {status.pending ? (
            <button
              type="button"
              className="q-btn primary"
              disabled={view.pending !== null}
              onClick={() => void applyPhoneOta()}
            >
              {t("about.ota.restart")}
            </button>
          ) : (
            <button
              type="button"
              className="q-btn secondary"
              disabled={view.pending !== null || status.checking}
              onClick={() => void checkPhoneOta()}
            >
              {t("about.checkForUpdates")}
            </button>
          )}
        </div>
      </div>
    </>
  );
}
