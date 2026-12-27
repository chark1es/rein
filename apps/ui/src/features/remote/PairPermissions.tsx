import { CheckIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import type { PairScope } from "@/gen";
import { scopeLabel, scopeSub } from "./pairingScopeLabels";
import {
  DEFAULT_PAIR_SCOPES,
  orderedScopes,
  READ_ONLY_PAIR_SCOPES,
  SCOPE_OPTIONS,
  toggleScope,
} from "./pairingScopes";

/**
 * What the device being paired may do, like T3 Code's pairing dialog: every
 * permission this device can give starts on, and the person narrows it.
 */
export function PairPermissions({
  scopes,
  grantable,
  host,
  onChange,
}: {
  scopes: readonly PairScope[];
  /** What this device holds itself; anything else is not offered. */
  grantable: readonly PairScope[];
  /** The computer the pairing is for. */
  host: string;
  onChange: (scopes: PairScope[]) => void;
}) {
  const { t } = useTranslation("settings");
  const preset = (wanted: readonly PairScope[]) =>
    onChange(orderedScopes(wanted.filter((scope) => grantable.includes(scope))));
  return (
    <section className="mt-3" aria-label={t("devices.pairing.permissions")}>
      <div className="mb-1 flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="font-medium">{t("devices.pairing.permissions")}</div>
          <div className="q-faint" style={{ fontSize: 12 }}>
            {t("devices.pairing.permissionsHint")}
          </div>
        </div>
        <div className="flex gap-1.5">
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => preset(READ_ONLY_PAIR_SCOPES)}
          >
            {t("devices.pairing.readOnly")}
          </button>
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => preset(DEFAULT_PAIR_SCOPES)}
          >
            {t("devices.pairing.standard")}
          </button>
        </div>
      </div>
      <div className="q-pair-scopes">
        {SCOPE_OPTIONS.filter((scope) => grantable.includes(scope.id)).map((scope) => {
          const on = scope.locked || scopes.includes(scope.id);
          const sub =
            on && scope.id === "terminal" ? t("devices.pairing.terminalNote") : scopeSub(scope.id);
          return (
            <label key={scope.id} className="q-pair-scope">
              <input
                type="checkbox"
                className="sr-only"
                checked={on}
                disabled={scope.locked}
                onChange={() => onChange(toggleScope(scopes, scope.id))}
              />
              <span className={`q-check${on ? " on" : ""}`} aria-hidden>
                {on ? <CheckIcon className="q-icon s14" strokeWidth={2} /> : null}
              </span>
              <span>
                <span className="font-medium">{scopeLabel(scope.id)}</span>
                {sub ? <span className="q-faint sub">{sub}</span> : null}
              </span>
            </label>
          );
        })}
      </div>
      {scopes.includes("admin") ? (
        <div className="q-faint" style={{ fontSize: 12, marginTop: 8 }}>
          {t("devices.pairing.adminNote", { host })}
        </div>
      ) : null}
    </section>
  );
}
