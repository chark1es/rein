import { useEffect } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { settingsPath } from "@/lib/settings";
import { navigate } from "@/lib/store/appStore";

import { loadVaultSwitch, setVaultSync, useVaultSwitch } from "./store";

/**
 * Settings → Labs → Sync memory and instructions (ADR-249): the account's
 * switch, off by default. Only an app a person signed in to may turn it;
 * every computer of the account hears it. Notes sync on computers where
 * memory is on; instructions sync either way.
 */
export function SyncLabsGroup() {
  const { t } = useTranslation("settings");
  const on = useVaultSwitch((value) => value.on);
  const unavailable = useVaultSwitch((value) => value.unavailable);
  const saving = useVaultSwitch((value) => value.saving);
  const error = useVaultSwitch((value) => value.error);
  useEffect(() => {
    void loadVaultSwitch();
  }, []);
  return (
    <div className="q-group">
      <h2>{t("labs.vaultGroup")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.vaultSync")}</div>
          <div className="s">
            {unavailable === "signed_out"
              ? t("labs.vaultSignedOut")
              : unavailable === "needs_relay"
                ? t("labs.vaultNeedsRelay")
                : t("labs.vaultSyncHint")}
          </div>
        </div>
        {unavailable ? null : (
          <div className="ctl">
            {on ? (
              <Button
                size="sm"
                variant="ghost"
                onClick={() =>
                  navigate({ kind: "placeholder", surface: "settings", path: settingsPath("sync") })
                }
              >
                {t("labs.vaultOpen")}
              </Button>
            ) : null}
            <Switch
              checked={on === true}
              aria-label={t("labs.vaultSync")}
              disabled={on === null || saving}
              onCheckedChange={(next) => void setVaultSync(next)}
            />
          </div>
        )}
      </div>
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {error}
        </p>
      ) : null}
      <p className="q-field-note">{on ? t("labs.vaultOnNote") : t("labs.vaultOffNote")}</p>
    </div>
  );
}
