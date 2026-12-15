/**
 * Settings → Labs → Agent browser access (ADR-148): whether the computer in
 * front gives its agents the `browser_*` tools. Off by default; changing it
 * needs the `admin` permission. A computer before this feature says it needs
 * an update. The switch follows the setting as it changes on any device
 * (`browser_agent_changed`), as the desktop's hosting does, and reads it
 * again after every reconnect.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Switch } from "@/components/ui/switch";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { getClient, onClientChange } from "@/lib/store/appStore";
import { agentSettingChanged } from "./agentSetting";

type Setting = { on: boolean; editable: boolean } | "unsupported" | null;

function read(answer: unknown): { on: boolean; editable: boolean } | null {
  if (!answer || typeof answer !== "object" || !("settings" in answer)) return null;
  const body = answer as { settings: { agent_access: boolean }; editable?: boolean };
  return { on: body.settings.agent_access === true, editable: body.editable !== false };
}

export function BrowserAgentSetting() {
  const { t } = useTranslation(["settings", "common"]);
  // The computer in front: the setting is that computer's.
  const [client, setClient] = useState(getClient);
  useEffect(() => onClientChange(setClient), []);
  const [setting, setSetting] = useState<Setting>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    setSetting(null);
    setError(null);
    const load = async () => {
      try {
        const answer = await client.request({ type: "browser", request: { type: "get_settings" } });
        if (live) setSetting(read(answer));
      } catch (caught) {
        if (!live) return;
        const proto = toProtoError(caught);
        if (proto.code === "unsupported") setSetting("unsupported");
        else setError(errorWords(proto).message);
      }
    };
    // Changed on another device (or by this one): the computer tells every
    // connection that read the setting.
    const off = client.onBrowserAgentChanged((settings) => {
      if (!live) return;
      setSetting((current) => ({
        on: settings.agent_access === true,
        editable: current && current !== "unsupported" ? current.editable : false,
      }));
    });
    // The computer forgets a connection's watch when it closes: each new
    // connection reads the setting again, which shows what changed while
    // this one was away and watches from the new connection.
    const offReady = client.onReady(() => void load());
    void load();
    return () => {
      live = false;
      off();
      offReady();
    };
  }, [client]);

  const toggle = async (on: boolean) => {
    setSaving(true);
    setError(null);
    try {
      const answer = await client.request({
        type: "browser",
        request: { type: "set_agent_access", enabled: on },
      });
      setSetting(read(answer));
      agentSettingChanged();
    } catch (caught) {
      setError(errorWords(toProtoError(caught)).message);
    } finally {
      setSaving(false);
    }
  };

  const value = setting && setting !== "unsupported" ? setting : null;
  return (
    <div className="q-group">
      <h2>{t("labs.browser")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.browserAgent")}</div>
          <div className="s">{t("labs.browserAgentHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={value?.on === true}
            aria-label={t("labs.browserAgent")}
            disabled={!value?.editable || saving}
            onCheckedChange={(on) => void toggle(on)}
          />
        </div>
      </div>
      {setting === "unsupported" ? (
        <p className="q-field-note">{t("labs.browserAgentUpdate")}</p>
      ) : null}
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {error}
        </p>
      ) : null}
      <p className="q-field-note">{t("labs.browserAgentNote")}</p>
      <p className="q-field-note">{t("labs.browserAgentReach")}</p>
    </div>
  );
}
