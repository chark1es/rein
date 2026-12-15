/**
 * Settings → Labs → Devices (ADR-153): the computer's two switches. Devices
 * shows its simulators, emulators and Android phones in a thread's Device
 * tab; Agents can use devices lists the `device_*` tools to the agents rein
 * runs there.
 *
 * The switches are read on their own, never through a device listing, so a
 * stalled `adb` cannot leave them unusable.
 */

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Switch } from "@/components/ui/switch";
import type { ProtoError } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import {
  setDevicesSettings,
  useDevicesEnabled,
  useDevicesSettings,
  useFrontClient,
} from "./devicesStore";

export function DevicesLabsGroup() {
  const { t } = useTranslation("settings");
  const client = useFrontClient();
  const enabled = useDevicesEnabled(client);
  const { switches, editable, error: readError } = useDevicesSettings(client);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);

  const save = async (settings: { enabled?: boolean; agent_tools?: boolean }) => {
    setSaving(true);
    setError(await setDevicesSettings(client, settings));
    setSaving(false);
  };

  if (enabled === null) return null;
  const canEdit = editable === true && switches !== null;
  const agentTools = switches?.agent_tools ?? false;
  const shown = error ?? (switches === null ? readError : null);
  return (
    <div className="q-group">
      <h2>{t("labs.devices")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.devicesSwitch")}</div>
          <div className="s">{t("labs.devicesHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={enabled}
            aria-label={t("labs.devicesSwitch")}
            disabled={saving || !canEdit}
            onCheckedChange={() => void save({ enabled: !enabled })}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.deviceAgents")}</div>
          <div className="s">{t("labs.deviceAgentsHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={enabled && agentTools}
            aria-label={t("labs.deviceAgents")}
            disabled={saving || !canEdit || !enabled}
            onCheckedChange={() => void save({ agent_tools: !agentTools })}
          />
        </div>
      </div>
      {shown ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {errorWords(shown).message}
        </p>
      ) : null}
      <p className="q-field-note">
        {editable === false ? t("labs.devicesNotAdmin") : t("labs.devicesOffNote")}
      </p>
    </div>
  );
}
