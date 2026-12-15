import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Switch } from "@/components/ui/switch";
import type { ProtoError } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { navigate } from "@/lib/store/appStore";
import { loadWorkflowSettings, setWorkflowsEnabled, useWorkflows } from "./store";

/**
 * Settings → Labs → Workflows (ADR-152): one switch per computer, owned by
 * its daemon. Shown only on a computer whose rein runs workflows.
 */
export function WorkflowsLabsGroup() {
  const { t } = useTranslation("settings");
  const supported = useWorkflows((state) => state.supported);
  const settings = useWorkflows((state) => state.settings);
  const saving = useWorkflows((state) => state.saving);
  const [error, setError] = useState<ProtoError | null>(null);
  useEffect(() => {
    void loadWorkflowSettings();
  }, []);
  if (supported === false) return null;
  const on = settings?.settings.enabled === true;
  return (
    <div className="q-group">
      <h2>{t("labs.automation")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.workflows")}</div>
          <div className="s">{t("labs.workflowsHint")}</div>
        </div>
        <div className="ctl">
          {on ? (
            <button
              type="button"
              className="q-btn ghost"
              onClick={() =>
                navigate({ kind: "placeholder", surface: "library", path: "/library/workflows" })
              }
            >
              {t("labs.workflowsOpen")}
            </button>
          ) : null}
          <Switch
            checked={on}
            aria-label={t("labs.workflows")}
            disabled={!settings || saving || !settings.editable}
            onCheckedChange={() => void setWorkflowsEnabled(!on).then(setError)}
          />
        </div>
      </div>
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
      <p className="q-field-note">{t("labs.workflowsOffNote")}</p>
    </div>
  );
}
