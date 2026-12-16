import { useTranslation } from "react-i18next";

import { Switch } from "@/components/ui/switch";

/** "Mixed", where the computers in scope disagree on a value. */
export function MixedLabel() {
  const { t } = useTranslation("settings");
  return <span className="q-mixed">{t("scope.mixed")}</span>;
}

/**
 * A switch for a setting the computers in scope may disagree on (T3 Code's
 * mixed switch): while they do it reads "Mixed" and shows off, and turning
 * it on writes on to every computer.
 */
export function ScopedSwitch({
  checked,
  mixed,
  onChange,
  label,
  disabled = false,
}: {
  checked: boolean;
  mixed: boolean;
  onChange: (next: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  const { t } = useTranslation("settings");
  return (
    <>
      {mixed ? <MixedLabel /> : null}
      <Switch
        checked={mixed ? false : checked}
        aria-label={mixed ? `${label}: ${t("scope.mixed")}` : label}
        disabled={disabled}
        onCheckedChange={() => onChange(mixed ? true : !checked)}
      />
    </>
  );
}
