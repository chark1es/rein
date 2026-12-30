/**
 * Welcome page WSL section (ADR-179): shown once when WSL is detected on a
 * Windows desktop so a person can install rein headless into every WSL
 * distribution in one click alongside their agents and phone setup.
 */

import { CheckIcon } from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { BusyIcon } from "@/components/common/BusyIcon";
import { SwapLabel } from "@/components/common/SwapLabel";
import { cn } from "@/lib/utils";
import { useWslDetail } from "./WslFallbackNotice";
import { installAllWsl, installWslDistro, startWslStore, useWsl } from "./wslStore";

export function WslWelcomeSection() {
  const { t } = useTranslation(["welcome", "settings", "common"]);
  const detail = useWslDetail();
  const { snapshot, busy } = useWsl();

  useEffect(() => {
    startWslStore();
  }, []);

  if (!snapshot?.available || snapshot.distros.length === 0) {
    return null;
  }

  const distros = snapshot.distros;
  const anyMissing = distros.some(
    (d) => d.state === "not_installed" || d.state === "failed" || d.state === "stopped",
  );
  const anyInstalling = distros.some((d) => d.state === "installing");

  return (
    <section className="q-group" aria-labelledby="welcome-wsl">
      <div className="q-group-head">
        <h2 id="welcome-wsl">{t("welcome:wsl.title")}</h2>
        {anyMissing || anyInstalling ? (
          <button
            type="button"
            className="q-btn primary"
            disabled={busy || anyInstalling}
            onClick={() => void installAllWsl()}
          >
            {anyInstalling ? <BusyIcon /> : null}
            <SwapLabel
              labels={[t("settings:wsl.installAll"), t("welcome:wsl.installing")]}
              on={anyInstalling}
            />
          </button>
        ) : null}
      </div>
      <p className="desc">{t("welcome:wsl.lead")}</p>
      <div className="q-welcome-agents">
        {distros.map((distro) => (
          <div key={distro.name} className="q-field">
            <div className="lab">
              <div className="t q-harness-name">
                {distro.name}
                {distro.port ? (
                  <code className="q-mono q-muted">{`127.0.0.1:${distro.port}`}</code>
                ) : null}
              </div>
              <div className="s flex items-center gap-1.5">
                <span
                  className={cn(
                    "q-dot",
                    distro.state === "running"
                      ? "on"
                      : distro.state === "failed"
                        ? "off bad"
                        : distro.state === "installing" || distro.state === "update_available"
                          ? "warn"
                          : "off",
                  )}
                  aria-hidden
                />
                <span>
                  {distro.state === "running"
                    ? t("settings:wsl.status.running")
                    : distro.state === "installing"
                      ? t("settings:wsl.status.installing")
                      : distro.state === "failed"
                        ? t("settings:wsl.status.failed")
                        : distro.state === "update_available"
                          ? t("settings:wsl.status.updateAvailable")
                          : distro.state === "stopped"
                            ? t("settings:wsl.status.stopped")
                            : t("settings:wsl.status.notInstalled")}
                </span>
                {(distro.state === "failed" || distro.state === "update_available") &&
                distro.error ? (
                  <span className="q-danger">{`· ${detail(distro.error)}`}</span>
                ) : null}
              </div>
            </div>
            <div className="ctl q-harness-ctl">
              {distro.state === "running" ? (
                <span className="q-welcome-ok">
                  <CheckIcon className="q-icon s14" strokeWidth={1.75} aria-hidden />
                </span>
              ) : distro.error === "wsl_confirm_legacy_restart" ? (
                <button
                  type="button"
                  className="q-btn secondary sm"
                  disabled={busy}
                  onClick={() => void installWslDistro(distro.name, true)}
                >
                  {t("settings:wsl.confirmRestart")}
                </button>
              ) : distro.state === "failed" ? (
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={busy}
                  onClick={() => void installWslDistro(distro.name)}
                >
                  {t("common:retry")}
                </button>
              ) : distro.state === "not_installed" ? (
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={busy}
                  onClick={() => void installWslDistro(distro.name)}
                >
                  {t("settings:wsl.installOne")}
                </button>
              ) : null}
            </div>
          </div>
        ))}
      </div>
    </section>
  );
}
