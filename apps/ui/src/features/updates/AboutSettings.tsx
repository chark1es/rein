import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Switch } from "@/components/ui/switch";
import { ManagedPolicyRows } from "@/features/managedPolicy/ManagedPolicyRows";
import { formatNumber, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import type { AppUpdateState } from "@/lib/platform/appUpdate";
import { updateShell } from "@/lib/platform/appUpdate";
import { useApp } from "@/lib/store/appStore";
import { canCheck, notAppliedVersion, readyVersion } from "./appUpdateLogic";
import {
  checkForAppUpdates,
  downloadAppUpdate,
  requestAppRestart,
  setAutoCheck,
  useAppUpdate,
} from "./appUpdateStore";
import { PhoneInterfaceRows } from "./PhoneInterface";
import { usePhoneOta } from "./phoneOtaStore";

function checkedLabel(checkedAtMs: number, now = Date.now()): string {
  if (now - checkedAtMs < 60_000) return i18n.t("settings:about.justNow");
  return formatRelativeTime(checkedAtMs, now);
}

/** The one-line status under "Version", in the active language. */
export function aboutStatus(
  update: AppUpdateState,
  pending: "check" | "download" | "install" | null,
): string {
  const t = i18n.t.bind(i18n);
  if (update.policyUnreadable) return t("settings:about.policyUnreadable");
  if (!update.enabled) {
    return update.managedBy
      ? t("settings:about.managedOff", { organization: update.managedBy })
      : t("settings:about.disabled");
  }
  const ready = readyVersion(update);
  if (ready && pending === "install") return t("shell:update.restarting");
  if (ready && update.errorContext === "install") {
    return t("shell:update.installFailed", { version: ready });
  }
  // A newer release failed to download; the older download stays ready
  // ("Restart to update" still installs it), and the line says what failed.
  if (
    ready &&
    update.errorContext === "download" &&
    update.availableVersion &&
    update.availableVersion !== ready
  ) {
    return t("shell:update.downloadFailed", { version: update.availableVersion });
  }
  if (ready) {
    return update.notAppliedVersion === ready
      ? t("shell:update.notApplied", { version: ready })
      : t("settings:about.ready", { version: ready });
  }
  if (update.status === "checking" || pending === "check") return t("common:checking");
  if (update.status === "downloading") {
    return update.downloadPercent === null
      ? t("shell:update.downloading")
      : t("shell:update.downloadingPercent", {
          percent: formatNumber(update.downloadPercent / 100, { style: "percent" }),
        });
  }
  if (update.errorContext === "download" && update.availableVersion) {
    return t("shell:update.downloadFailed", { version: update.availableVersion });
  }
  // Known from startup: the last restart did not install it. Said before a
  // failed check, which is often why (an offline relaunch).
  const notApplied = notAppliedVersion(update);
  if (notApplied) return t("shell:update.notApplied", { version: notApplied });
  if (update.status === "error" && update.errorContext === "check") {
    return t("shell:update.unreachable");
  }
  if (update.availableVersion) {
    return t("settings:about.available", { version: update.availableVersion });
  }
  if (update.status === "up-to-date") return t("settings:about.upToDate");
  return t("settings:about.notChecked");
}

/** Settings → General → About: version, update state and the auto-check toggle. */
/** `children` are more rows for the end of its card. */
export function AboutSettings({ children }: { children?: ReactNode }) {
  const { t } = useTranslation(["settings", "common", "shell"]);
  const supported = useAppUpdate((view) => view.supported);
  const update = useAppUpdate((view) => view.update);
  const pending = useAppUpdate((view) => view.pending);
  const held = useAppUpdate((view) => view.restartHeld);
  const daemonVersion = useApp((state) => state.serverVersion);
  // A phone build with interface updates on (ADR-120); off, only the stores update it.
  const phoneOta = usePhoneOta((view) => view.status?.enabled === true);
  const shell = updateShell();

  if (!supported || !update) {
    return (
      <div className="q-group">
        <h2>{t("about.title")}</h2>
        {/* The phone's own version and interface updates (ADR-120). */}
        {shell === "mobile" ? <PhoneInterfaceRows /> : null}
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("about.daemonVersion")}</div>
          </div>
          <div className="ctl">
            <span className="q-num q-muted">{daemonVersion ?? "—"}</span>
          </div>
        </div>
        <ManagedPolicyRows />
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("about.updates")}</div>
            <div className="s">
              {shell !== "mobile"
                ? t("about.webUpdates")
                : phoneOta
                  ? t("about.mobileUpdatesOta")
                  : t("about.mobileUpdates")}
            </div>
          </div>
        </div>
        {children}
      </div>
    );
  }

  const ready = readyVersion(update);
  // The check is the retry: it downloads the update again.
  const retryNotApplied = notAppliedVersion(update) !== null;
  const downloadFailed =
    !ready && update.errorContext === "download" && update.availableVersion !== null;

  return (
    <div className="q-group">
      <h2>{t("about.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("about.version")}</div>
          <div className="s" role="status" aria-live="polite">
            {ready && held ? t("shell:update.othersFirst") : aboutStatus(update, pending)}
          </div>
        </div>
        <div className="ctl">
          <span className="q-num q-muted">{update.currentVersion}</span>
          {ready ? (
            // A downloaded update keeps the manual check: a newer release
            // may have shipped since, and the person may want to know.
            <>
              <button
                type="button"
                className="q-btn secondary"
                disabled={!canCheck(update, pending)}
                onClick={() => void checkForAppUpdates()}
              >
                {t("about.checkForUpdates")}
              </button>
              <button
                type="button"
                className="q-btn primary"
                disabled={pending !== null || held}
                onClick={requestAppRestart}
              >
                {t("shell:update.restart")}
              </button>
            </>
          ) : downloadFailed ? (
            <button
              type="button"
              className="q-btn secondary"
              disabled={pending !== null}
              onClick={() => void downloadAppUpdate()}
            >
              {t("about.retryDownload")}
            </button>
          ) : (
            <button
              type="button"
              className="q-btn secondary"
              disabled={!canCheck(update, pending)}
              onClick={() => void checkForAppUpdates()}
            >
              <SwapLabel
                labels={[t("about.checkForUpdates"), t("common:tryAgain")]}
                on={retryNotApplied}
              />
            </button>
          )}
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("about.lastChecked")}</div>
        </div>
        <div className="ctl">
          <span className="q-muted">
            {update.checkedAt ? checkedLabel(update.checkedAt) : t("about.never")}
          </span>
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("about.checkAutomatically")}</div>
          <div className="s">
            {update.autoCheckLocked && update.managedBy
              ? t("about.managedCheck", { organization: update.managedBy })
              : t("about.checkAutomaticallyHint")}
          </div>
        </div>
        <div className="ctl">
          <Switch
            checked={update.autoCheck}
            disabled={!update.enabled || update.autoCheckLocked === true}
            aria-label={t("about.checkAutomaticallyLabel")}
            onCheckedChange={() => void setAutoCheck(!update.autoCheck)}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("about.daemonVersion")}</div>
        </div>
        <div className="ctl">
          <span className="q-num q-muted">{daemonVersion ?? "—"}</span>
        </div>
      </div>
      <ManagedPolicyRows />
      {children}
    </div>
  );
}
