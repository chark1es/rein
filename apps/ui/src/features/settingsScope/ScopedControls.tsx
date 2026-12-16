import { useTranslation } from "react-i18next";

import { Switch } from "@/components/ui/switch";
import { formatList } from "@/lib/i18n";

import type { ScopeComputer } from "./scope";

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

/**
 * Names the computers in scope that these settings do not reach as they
 * stand: too old for them (they keep their own), or not readable just now.
 */
export function OutdatedNote({
  computers,
  unreadable = [],
}: {
  computers: readonly ScopeComputer[];
  unreadable?: readonly ScopeComputer[];
}) {
  const { t } = useTranslation("settings");
  if (computers.length === 0 && unreadable.length === 0) return null;
  return (
    <>
      {computers.length > 0 ? (
        <p className="q-field-note">
          {t("scope.outdated", {
            computers: formatList(computers.map((computer) => computer.name)),
            count: computers.length,
          })}
        </p>
      ) : null}
      {unreadable.length > 0 ? (
        <p className="q-field-note" role="status">
          {t("scope.unreadable", {
            computers: formatList(unreadable.map((computer) => computer.name)),
            count: unreadable.length,
          })}
        </p>
      ) : null}
    </>
  );
}
