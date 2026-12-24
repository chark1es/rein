import "@/styles/appearance.css";
import { Radio, RadioGroup } from "@ui-sdk/react/radio";
import { type CSSProperties, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { MachineColor } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { setMachineColor, useApp } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey, machineIdOf } from "@/lib/store/machines";
import { MACHINE_COLOR_ORDER, MACHINE_COLORS } from "@/lib/theme/machineColors";
import { cn } from "@/lib/utils";

/** A connected computer and the colour it keeps (ADR-150). */
export type ColorRow = {
  key: MachineKey;
  name: string;
  seed: string;
  color: MachineColor | null;
  supported: boolean | undefined;
};

/** Every computer connected here, the only ones that can be given a colour. */
export function useColorRows(): ColorRow[] {
  const machines = useApp((state) => state.machines);
  const focus = useApp((state) => state.focus);
  const elsewhere = useApp((state) => state.elsewhere);
  const own = useApp((state) =>
    state.focus === LOCAL_MACHINE
      ? state.daemonMachineId
      : (state.elsewhere[LOCAL_MACHINE]?.daemonMachineId ?? null),
  );
  return useMemo(() => {
    const connected = new Set<MachineKey>([...(focus ? [focus] : []), ...Object.keys(elsewhere)]);
    return [...connected].map((key) => ({
      key,
      name: machineName(key, machines[key]?.name),
      seed: machineIdOf(key) ?? own ?? key,
      color: machines[key]?.color ?? null,
      supported: machines[key]?.colorSupported,
    }));
  }, [machines, focus, elsewhere, own]);
}

/** Saving a computer's colour, and the line that says how it stands. */
export function useColorChoice(row: ColorRow) {
  const { t } = useTranslation("settings");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const choose = async (color: MachineColor | null) => {
    if (color === row.color) return;
    setBusy(true);
    setError(null);
    const result = await setMachineColor(row.key, color);
    setBusy(false);
    if (!result.ok) setError(result.error);
  };
  return {
    choose,
    // Only a computer that said it keeps a colour gets the picker: an older
    // daemon, or one whose hello has not arrived yet, cannot store one.
    disabled: busy || row.supported !== true,
    error,
    note:
      error ??
      (row.supported === false
        ? t("appearance.machineColors.update", { name: row.name })
        : row.supported === undefined
          ? t("appearance.machineColors.checking", { name: row.name })
          : row.color
            ? t(`appearance.machineColors.names.${row.color}`)
            : t("appearance.machineColors.none")),
  };
}

/** The swatches: no colour, or one of the six. */
export function ColorSwatches({
  row,
  choice,
  className,
}: {
  row: ColorRow;
  choice: ReturnType<typeof useColorChoice>;
  className?: string;
}) {
  const { t } = useTranslation("settings");
  const options: Array<MachineColor | null> = [null, ...MACHINE_COLOR_ORDER];
  return (
    <RadioGroup<MachineColor | "none">
      className={cn("q-mc-pick", className)}
      aria-label={t("appearance.machineColors.pickLabel", { name: row.name })}
      value={row.color ?? "none"}
      disabled={choice.disabled}
      onValueChange={(value) => void choice.choose(!value || value === "none" ? null : value)}
    >
      {options.map((color) => {
        const label = color
          ? t(`appearance.machineColors.names.${color}`)
          : t("appearance.machineColors.none");
        return (
          <Radio
            key={color ?? "none"}
            value={color ?? "none"}
            aria-label={label}
            title={label}
            className={cn("q-mc-opt", !color && "none")}
            style={(color ? { "--mc": MACHINE_COLORS[color] } : {}) as CSSProperties}
          />
        );
      })}
    </RadioGroup>
  );
}
