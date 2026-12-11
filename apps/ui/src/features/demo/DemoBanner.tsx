import { FlaskConicalIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { exitDemoMode, isDemoMode } from "./demoMode";

/**
 * The strip that says the app is showing sample data (ADR-069), with the way
 * out. Shown on every screen while demo mode is on; renders nothing otherwise.
 */
export function DemoBanner() {
  const { t } = useTranslation("shell");
  // Demo mode only changes across a restart, so one read per mount is enough.
  const [demo] = useState(isDemoMode);
  if (!demo) return null;
  return (
    <div
      role="status"
      className="q-banner q-banner-top"
      data-testid="demo-banner"
      title={t("demo.detail")}
    >
      <span className="ic">
        <FlaskConicalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>{t("demo.title")}</b> · {t("demo.detail")}
      </span>
      <button type="button" className="q-btn ghost q-offline-action" onClick={exitDemoMode}>
        {t("demo.exit")}
      </button>
    </div>
  );
}
