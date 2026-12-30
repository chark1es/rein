/**
 * Settings → Labs → Devices (ADR-153): the computer's two switches. Devices
 * shows its simulators, emulators and Android phones in a thread's Device
 * tab; Agents can use devices lists the `device_*` tools to the agents rein
 * runs there. Below them, for a device with admin access, the computers it
 * reaches more devices on over SSH, and the Expo accounts and Simlock pools it
 * uses devices of.
 *
 * The switches are read on their own, never through a device listing, so a
 * stalled `adb` cannot leave them unusable.
 */

import { type FormEvent, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapText } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { heldProps, LoadingAnnouncement } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import type { DeviceHostConfig, ProtoError } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords } from "@/lib/client/errors";
import { useApp } from "@/lib/store/appStore";
import { DeviceProviders } from "./DeviceProviders";
import {
  addDeviceHost,
  removeDeviceHost,
  setDevicesSettings,
  useDevicesEnabled,
  useDevicesSettings,
  useFrontClient,
} from "./devicesStore";

export function DevicesLabsGroup() {
  const { t } = useTranslation(["settings", "common"]);
  const client = useFrontClient();
  const enabled = useDevicesEnabled(client);
  const { switches, editable, hosts, providers, error: readError } = useDevicesSettings(client);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);

  const save = async (settings: { enabled?: boolean; agent_tools?: boolean }) => {
    setSaving(true);
    setError(await setDevicesSettings(client, settings));
    setSaving(false);
  };

  // Its hello says whether the computer has devices: one that never does shows
  // nothing, and until then the group stands here, off.
  const greeted = useApp((state) => state.connection.status === "online");
  if (enabled === null && greeted) return null;
  const on = enabled === true;
  const canEdit = editable === true && switches !== null;
  // Until the read says otherwise the forms stand in their final shape, empty.
  const reading = on && editable === null && !readError;
  const agentTools = switches?.agent_tools ?? false;
  const shown = error ?? (switches === null ? readError : null);
  return (
    <div className="q-lab">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.devicesSwitch")}</div>
          <div className="s">{t("labs.devicesHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={on}
            aria-label={t("labs.devicesSwitch")}
            disabled={saving || !canEdit}
            onCheckedChange={() => void save({ enabled: !on })}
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
            checked={on && agentTools}
            aria-label={t("labs.deviceAgents")}
            disabled={saving || !canEdit || !on}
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
        <SwapText
          texts={[t("labs.devicesOffNote"), t("labs.devicesNotAdmin")]}
          on={editable === false}
        />
      </p>
      {reading ? <LoadingAnnouncement label={t("common:loading")} /> : null}
      {reading || (on && editable) ? (
        <div className="contents" {...heldProps(reading)}>
          {reading || hosts ? <DeviceHosts client={client} hosts={hosts ?? []} /> : null}
          {reading || providers ? (
            <DeviceProviders client={client} providers={providers ?? []} />
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/** The computers this one reaches devices on over SSH. */
function DeviceHosts({ client, hosts }: { client: ReinClient; hosts: DeviceHostConfig[] }) {
  const { t } = useTranslation(["settings", "common"]);
  const [label, setLabel] = useState("");
  const [target, setTarget] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);

  const run = async (change: Promise<ProtoError | null>): Promise<boolean> => {
    setSaving(true);
    const failed = await change;
    setError(failed);
    setSaving(false);
    return failed === null;
  };
  const add = async (event: FormEvent) => {
    event.preventDefault();
    const address = target.trim();
    if (!address) return;
    if (await run(addDeviceHost(client, { label: label.trim() || address, target: address }))) {
      setLabel("");
      setTarget("");
    }
  };

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.deviceHosts")}</div>
          <div className="s">{t("labs.deviceHostsHint")}</div>
        </div>
      </div>
      {hosts.map((host) => (
        <div className="q-field" key={host.id}>
          <div className="lab">
            <div className="t">{host.label}</div>
            <div className="s q-mono">{host.target}</div>
          </div>
          <div className="ctl">
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              aria-label={t("labs.deviceHostRemove", { name: host.label })}
              onClick={() => void run(removeDeviceHost(client, host.id))}
            >
              {t("common:remove")}
            </Button>
          </div>
        </div>
      ))}
      <form
        className="mt-2 flex flex-wrap items-center gap-2"
        onSubmit={(event) => void add(event)}
      >
        <Input
          className="min-w-40 flex-1"
          value={target}
          maxLength={320}
          placeholder={t("labs.deviceHostTarget")}
          aria-label={t("labs.deviceHostTarget")}
          autoCapitalize="off"
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => setTarget(event.currentTarget.value)}
        />
        <Input
          className="min-w-32 flex-1"
          value={label}
          maxLength={64}
          placeholder={t("labs.deviceHostName")}
          aria-label={t("labs.deviceHostName")}
          onChange={(event) => setLabel(event.currentTarget.value)}
        />
        <Button type="submit" variant="secondary" size="sm" disabled={saving || !target.trim()}>
          {t("labs.deviceHostAdd")}
        </Button>
      </form>
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
    </>
  );
}
