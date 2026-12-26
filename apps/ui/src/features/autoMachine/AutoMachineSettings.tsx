import { useTranslation } from "react-i18next";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Switch } from "@/components/ui/switch";
import { machineName } from "@/hooks/use-inbox-input";
import { connectedMachines, sliceFor, useApp } from "@/lib/store/appStore";
import { useCapacities } from "./capacityStore";
import { roomText } from "./roomText";
import {
  MACHINE_PREFERENCES,
  type MachinePreference,
  preferenceOf,
  setAutomaticMachine,
  setMachinePreference,
  useAutoMachineSettings,
} from "./settings";

/**
 * Settings → Threads → Computer for new threads: whether a shared project's
 * new thread picks its computer by free memory and CPU, and which computers
 * it prefers or leaves to the person. This device's own setting.
 */
export function AutoMachineSettings() {
  const { t } = useTranslation(["settings", "dialogs"]);
  const { t: words } = useTranslation("dialogs");
  const settings = useAutoMachineSettings();
  const names = useApp((state) => state.machines);
  const connected = useApp((state) =>
    connectedMachines(state)
      .map((key) => `${key}\u0001${sliceFor(key, state)?.connection.status ?? ""}`)
      .join("\u0000"),
  );
  useCapacities();
  const online = new Map(
    connected
      .split("\u0000")
      .filter(Boolean)
      .map((entry) => {
        const [key = "", status = ""] = entry.split("\u0001");
        return [key, status === "online"] as const;
      }),
  );
  // A computer that is away keeps its row while it has a choice to show.
  const kept = Object.keys(settings.machines).filter((key) => key in names);
  const rows = [...new Set([...online.keys(), ...kept])]
    .map((key) => ({ key, name: machineName(key, names[key]?.name) }))
    .sort((left, right) => left.name.localeCompare(right.name));

  return (
    <div className="q-group">
      <h2>{t("threads.autoMachine.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.autoMachine.automatic")}</div>
          <div className="s">{t("threads.autoMachine.automaticHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            aria-label={t("threads.autoMachine.automatic")}
            checked={settings.automatic}
            onCheckedChange={setAutomaticMachine}
          />
        </div>
      </div>
      {settings.automatic
        ? rows.map(({ key, name }) => (
            <div className="q-field" key={key}>
              <div className="lab">
                <div className="t">{name}</div>
                <div className="s">
                  {online.get(key) ? roomText(key, words) : t("threads.autoMachine.offline")}
                </div>
              </div>
              <div className="ctl">
                <SegmentedControl
                  className="q-seg-stack"
                  aria-label={t("threads.autoMachine.preferenceFor", { computer: name })}
                  value={preferenceOf(settings, key)}
                  onValueChange={(value) => {
                    if (value) setMachinePreference(key, value as MachinePreference);
                  }}
                >
                  {MACHINE_PREFERENCES.map((preference) => (
                    <SegmentedControlItem key={preference} value={preference}>
                      {t(`threads.autoMachine.${preference}`)}
                    </SegmentedControlItem>
                  ))}
                </SegmentedControl>
              </div>
            </div>
          ))
        : null}
      {settings.automatic ? <p className="q-field-note">{t("threads.autoMachine.note")}</p> : null}
    </div>
  );
}
