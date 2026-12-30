/**
 * Settings → Labs → Compaction checkpoints (ADR-245).
 *
 * One switch for this machine, owned by its daemon. Every compaction is
 * recorded and shown either way, and Compact now works either way; the switch
 * decides whether the next message after a compaction carries rein's
 * checkpoint, and whether agents can read it with `rein__checkpoint_get`.
 */

import { useEffect } from "react";
import { useTranslation } from "react-i18next";

import { Switch } from "@/components/ui/switch";
import { errorWords } from "@/lib/client/errors";
import { useApp } from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";
import {
  loadCompactionSettings,
  setCompactionCheckpoints,
  useCompactionSettings,
} from "./settingsStore";

export function CompactionLabsSetting() {
  const { t } = useTranslation("settings");
  const { checkpoints, loading, saving, error } = useCompactionSettings();

  const owner = useApp(() => frontOwner());
  // biome-ignore lint/correctness/useExhaustiveDependencies: another computer in front has its own
  useEffect(() => {
    void loadCompactionSettings();
  }, [owner]);

  return (
    <div className="q-lab">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.compactionCheckpoints")}</div>
          <div className="s">{t("labs.compactionCheckpointsHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={checkpoints === true}
            aria-label={t("labs.compactionCheckpoints")}
            disabled={loading || saving || checkpoints === null}
            onCheckedChange={() => void setCompactionCheckpoints(checkpoints !== true)}
          />
        </div>
      </div>
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
      <p className="q-field-note">{t("labs.compactionCheckpointsOffNote")}</p>
    </div>
  );
}
