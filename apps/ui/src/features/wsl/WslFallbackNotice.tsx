/**
 * Quiet top notice shown when WSL-only mode fell back to the Windows daemon at
 * launch (ADR-179). Uses only startup namespaces (`shell`, `common`) so it
 * adds no lazy catalogue fetch at boot.
 */
import { AlertTriangleIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import type { WslFallbackNotice as FallbackKind } from "@/lib/platform/wslShell";
import { navigate } from "@/lib/store/appStore";
import { dismissWslFallback, useWsl } from "./wslStore";

/** Plain single-sentence reason for a WSL-only fallback notice. */
export function useWslFallbackReason(notice: FallbackKind | null): string {
  const { t } = useTranslation("shell");
  if (!notice) return "";
  switch (notice.kind) {
    case "wsl_unavailable":
      return t("wslFallback.wslUnavailable");
    case "no_distros":
      return t("wslFallback.noDistros");
    case "distro_missing":
      return t("wslFallback.distroMissing", { distro: notice.distro });
    case "start_failed":
      return t("wslFallback.startFailed", { distro: notice.distro, detail: notice.detail });
  }
}

export function WslFallbackNotice() {
  const { t } = useTranslation(["shell", "common"]);
  const notice = useWsl((state) => state.snapshot?.fallbackNotice ?? null);
  const reason = useWslFallbackReason(notice);

  if (!notice) return null;

  return (
    <section className="q-device-notice" aria-label={t("shell:wslFallback.region")}>
      <div className="q-device-notice-row" role="status">
        <AlertTriangleIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
        <span className="q-device-notice-text">{reason}</span>
        <span className="q-device-notice-actions">
          <button
            type="button"
            className="q-btn secondary sm"
            onClick={() => navigate({ kind: "hosts" })}
          >
            {t("shell:wslFallback.openSettings")}
          </button>
          <button
            type="button"
            className="q-btn ghost sm"
            onClick={() => void dismissWslFallback()}
          >
            {t("common:close")}
          </button>
        </span>
      </div>
    </section>
  );
}
