/**
 * Settings → Hosts → WSL (ADR-179).
 *
 * Shown on a Windows desktop when WSL is detected (or when WSL-only mode was
 * configured and fell back to Windows). Offers:
 * - "Use WSL only" + distribution picker (with Restart to apply)
 * - One-click "Install rein in WSL" for all distributions at once, with a
 *   per-distro status list and Retry / Update actions.
 *
 * Nothing is installed into any WSL distribution until the person clicks.
 */

import { RotateCwIcon } from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { BusyIcon } from "@/components/common/BusyIcon";

import { ChipSelect } from "@/components/common/ChipSelect";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Switch } from "@/components/ui/switch";
import type { DistroInstallState, WslDistroStatus } from "@/lib/platform/wslShell";
import { cn } from "@/lib/utils";
import { useWslDetail, useWslFallbackReason } from "./WslFallbackNotice";
import {
  dismissWslFallback,
  installAllWsl,
  installWslDistro,
  refreshWslState,
  relaunchForWsl,
  setWslOnlyMode,
  startWslStore,
  updateAllWsl,
  useWsl,
} from "./wslStore";

function dotClass(state: DistroInstallState): string {
  switch (state) {
    case "running":
      return "on";
    case "installing":
    case "update_available":
      return "warn";
    case "failed":
      return "off bad";
    case "not_installed":
    case "stopped":
      return "off";
  }
}

function stateLabel(state: DistroInstallState, t: (key: string) => string): string {
  switch (state) {
    case "not_installed":
      return t("wsl.status.notInstalled");
    case "installing":
      return t("wsl.status.installing");
    case "running":
      return t("wsl.status.running");
    case "stopped":
      return t("wsl.status.stopped");
    case "update_available":
      return t("wsl.status.updateAvailable");
    case "failed":
      return t("wsl.status.failed");
  }
}

function DistroRow({
  distro,
  isPrimary,
  busy,
}: {
  distro: WslDistroStatus;
  isPrimary: boolean;
  busy: boolean;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const detail = useWslDetail();
  const installing = distro.state === "installing";
  const actionDisabled = busy || installing;

  return (
    <div className="q-field">
      <div className="lab">
        <div className="t flex flex-wrap items-center gap-1.5">
          <span>{distro.name}</span>
          {distro.isDefault ? <span className="q-muted text-xs">{t("wsl.defaultTag")}</span> : null}
          {isPrimary ? <span className="q-badge you">{t("wsl.thisComputerTag")}</span> : null}
          <span className="q-muted text-xs">
            {t("wsl.versionTag", { version: String(distro.wslVersion) })}
          </span>
          {distro.installedVersion ? (
            <span className="q-mono q-muted text-xs">{distro.installedVersion}</span>
          ) : null}
          {distro.port ? (
            <span className="q-mono q-muted text-xs">{`127.0.0.1:${distro.port}`}</span>
          ) : null}
        </div>
        <div className="s flex flex-wrap items-center gap-1.5">
          <span className={cn("q-dot", dotClass(distro.state))} aria-hidden />
          <span>{stateLabel(distro.state, (key) => t(key as never))}</span>
          {(distro.state === "failed" || distro.state === "update_available") && distro.error ? (
            <span className="q-danger">{`· ${detail(distro.error)}`}</span>
          ) : null}
        </div>
      </div>
      <div className="ctl">
        {installing ? (
          <BusyIcon className="s14 q-muted" />
        ) : distro.state === "not_installed" ? (
          <button
            type="button"
            className="q-btn secondary sm"
            disabled={actionDisabled}
            onClick={() => void installWslDistro(distro.name)}
          >
            {t("wsl.installOne")}
          </button>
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
            className="q-btn secondary sm"
            disabled={actionDisabled}
            onClick={() => void installWslDistro(distro.name)}
          >
            {t("common:retry")}
          </button>
        ) : distro.state === "update_available" ? (
          <button
            type="button"
            className="q-btn secondary sm"
            disabled={actionDisabled}
            onClick={() => void installWslDistro(distro.name)}
          >
            {t("wsl.updateOne")}
          </button>
        ) : distro.state === "stopped" ? (
          <button
            type="button"
            className="q-btn ghost sm"
            disabled={actionDisabled}
            onClick={() => void installWslDistro(distro.name)}
          >
            {t("wsl.startOne")}
          </button>
        ) : null}
      </div>
    </div>
  );
}

export function WslSection() {
  const { t } = useTranslation(["settings", "shell", "common"]);
  const { snapshot, busy, error } = useWsl();
  const detail = useWslDetail();
  const fallbackReason = useWslFallbackReason(snapshot?.fallbackNotice ?? null);

  useEffect(() => {
    startWslStore();
  }, []);

  if (
    !snapshot ||
    (!snapshot.available &&
      !snapshot.discoveryFailed &&
      !snapshot.wslOnly &&
      !snapshot.fallbackNotice)
  ) {
    return null;
  }

  const distros = snapshot.distros;
  const defaultDistro = distros.find((d) => d.isDefault)?.name ?? distros[0]?.name ?? null;
  const selectedDistro = snapshot.wslOnlyDistro ?? defaultDistro;
  const hasInstallable = distros.some(
    (d) => d.state === "not_installed" || d.state === "failed" || d.state === "stopped",
  );
  const hasUpdates = distros.some((d) => d.state === "update_available");
  const anyInstalling = distros.some((d) => d.state === "installing");

  return (
    <div className="q-group" data-testid="wsl-settings-section">
      <div className="q-group-head">
        <h2>{t("wsl.heading")}</h2>
        <div className="q-harness-head">
          <RefreshButton onRefresh={async () => (await refreshWslState())?.available === true} />
          {snapshot.available && hasInstallable ? (
            <button
              type="button"
              className="q-btn secondary sm"
              disabled={busy || anyInstalling}
              onClick={() => void installAllWsl()}
            >
              <SwapLabel
                labels={[t("wsl.installAll"), t("wsl.status.installing")]}
                on={anyInstalling}
              />
            </button>
          ) : snapshot.available && hasUpdates ? (
            <button
              type="button"
              className="q-btn secondary sm"
              disabled={busy || anyInstalling}
              onClick={() => void updateAllWsl()}
            >
              {t("wsl.updateAll")}
            </button>
          ) : null}
        </div>
      </div>
      <p className="desc">{t("wsl.lead")}</p>

      {snapshot.discoveryFailed ? (
        <p role="alert" className="q-danger text-xs">
          {t("wsl.discoveryFailed")}
        </p>
      ) : null}

      {snapshot.fallbackNotice ? (
        <div className="q-banner mb-3" role="status">
          <span>{fallbackReason}</span>
          <span className="ml-auto flex items-center gap-2">
            {snapshot.wslOnly ? (
              <button
                type="button"
                className="q-btn secondary sm"
                disabled={busy}
                onClick={() => void setWslOnlyMode(false, null)}
              >
                {t("wsl.switchToWindows")}
              </button>
            ) : null}
            <button
              type="button"
              className="q-btn ghost sm"
              onClick={() => void dismissWslFallback()}
            >
              {t("common:close")}
            </button>
          </span>
        </div>
      ) : null}

      {error ? (
        <p className="q-danger text-xs mt-0 mb-3" role="alert">
          {detail(error)}
        </p>
      ) : null}

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("wsl.wslOnlyTitle")}</div>
          <div className="s">
            {snapshot.activePrimaryDistro
              ? t("wsl.wslOnlyActive", { distro: snapshot.activePrimaryDistro })
              : t("wsl.wslOnlyDesc")}
          </div>
        </div>
        <div className="ctl">
          <Switch
            checked={snapshot.wslOnly}
            aria-label={t("wsl.wslOnlyTitle")}
            disabled={
              busy ||
              anyInstalling ||
              (!snapshot.wslOnly && (!snapshot.available || distros.length === 0))
            }
            onCheckedChange={(checked) => {
              void setWslOnlyMode(checked, checked ? selectedDistro : null);
            }}
          />
        </div>
      </div>

      {snapshot.available && distros.length > 0 ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("wsl.distroTitle")}</div>
            <div className="s">{t("wsl.distroDesc")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              value={selectedDistro ?? ""}
              label={t("wsl.distroTitle")}
              disabled={busy || anyInstalling}
              options={distros.map((d) => ({
                value: d.name,
                label: d.isDefault ? t("wsl.distroDefaultOption", { name: d.name }) : d.name,
              }))}
              onChange={(next) => {
                void setWslOnlyMode(snapshot.wslOnly, next);
              }}
            />
          </div>
        </div>
      ) : null}

      {snapshot.restartRequired ? (
        <div className="q-field" role="status">
          <div className="lab">
            <div className="t">{t("wsl.restartTitle")}</div>
            <div className="s">{t("wsl.restartDesc")}</div>
          </div>
          <div className="ctl">
            <button
              type="button"
              className="q-btn primary sm"
              disabled={busy}
              onClick={() => void relaunchForWsl()}
            >
              <RotateCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("wsl.restartNow")}
            </button>
          </div>
        </div>
      ) : null}

      {snapshot.available ? (
        distros.length === 0 ? (
          <p className="q-muted text-xs mt-2 mb-0">{t("wsl.noDistros")}</p>
        ) : (
          distros.map((distro) => (
            <DistroRow
              key={distro.name}
              distro={distro}
              isPrimary={
                snapshot.activePrimaryDistro !== null &&
                snapshot.activePrimaryDistro.toLowerCase() === distro.name.toLowerCase()
              }
              busy={busy}
            />
          ))
        )
      ) : null}
    </div>
  );
}
