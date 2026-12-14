import type { PairScope } from "@/gen";
import { formatList, i18n } from "@/lib/i18n";
import { SCOPE_OPTIONS } from "./pairingScopes";

const ALL_SCOPES: readonly PairScope[] = SCOPE_OPTIONS.map((option) => option.id);

/** A scope's name in the active language. */
export function scopeLabel(scope: PairScope): string {
  return i18n.t(`settings:devices.scopes.${scope}.label`);
}

/**
 * A scope's second line in the active language, or "" when it has none (the
 * catalogue keeps an empty value for a scope without one).
 */
export function scopeSub(scope: PairScope): string {
  return i18n.t(`settings:devices.scopes.${scope}.sub`);
}

/** The Scopes column: "All", or the held scopes by name. */
export function scopesLabel(scopes: readonly PairScope[] | undefined): string {
  if (!scopes || scopes.length === 0 || scopes.length === ALL_SCOPES.length) {
    return i18n.t("settings:devices.scopes.all");
  }
  const names = scopes
    .filter((scope) => scope !== "view")
    .map((scope) => (ALL_SCOPES.includes(scope) ? scopeLabel(scope) : scope));
  return names.length === 0
    ? i18n.t("settings:devices.scopes.viewOnly")
    : formatList(names, "conjunction", "narrow");
}
