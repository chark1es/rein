import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { useComputerSetting } from "@/features/settingsScope/resource";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import { formatRelativeTime } from "@/lib/i18n";
import {
  cleanupDayOptions,
  cleanupNeedsConfirmation,
  keptReason,
  worktreeCleanupResource,
} from "./cleanup";
import { MiddlePath } from "./WorktreePath";
import { worktreeSettingsResource } from "./worktreeStore";

const OFF = "off";

/**
 * Settings → Worktrees → Clean up finished worktrees (ADR-267): off until a
 * person chooses a number of days on this computer. A daemon too old for it
 * leaves it out of its settings, and nothing is offered.
 */
export function WorktreeCleanup({ computer }: { computer: ScopeComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const { value, saving, save } = useComputerSetting(worktreeSettingsResource, computer);
  const [confirming, setConfirming] = useState<number | null>(null);
  if (!value?.cleanup) return null;
  const days = value.cleanup.after_days;
  const choose = (after_days: number | null) => void save({ cleanup: { after_days } });
  return (
    <div className="q-group">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("worktrees.cleanup.title")}</div>
          <div className="s">{t("worktrees.cleanup.hint")}</div>
          <div className="s">{t("worktrees.cleanup.ignoredLost")}</div>
        </div>
        <div className="ctl">
          <ChipSelect
            label={t("worktrees.cleanup.title")}
            value={days === null ? OFF : String(days)}
            disabled={saving}
            options={[
              { value: OFF, label: t("worktrees.cleanup.off") },
              ...cleanupDayOptions(days).map((count) => ({
                value: String(count),
                label: t("worktrees.cleanup.after", { count }),
              })),
            ]}
            onChange={(picked) => {
              const next = picked === OFF ? null : Number(picked);
              if (next === days) return;
              if (cleanupNeedsConfirmation(days, next)) setConfirming(next);
              else choose(next);
            }}
          />
        </div>
      </div>
      <CleanupReport computer={computer} on={days !== null} />
      <ConfirmDialog
        open={confirming !== null}
        title={t("worktrees.cleanup.confirmTitle", { computer: computer.name })}
        description={t("worktrees.cleanup.confirm", { count: confirming ?? 0 })}
        confirmLabel={t("worktrees.cleanup.turnOn")}
        onOpenChange={(open) => {
          if (!open) setConfirming(null);
        }}
        onConfirm={() => {
          if (confirming !== null) choose(confirming);
          setConfirming(null);
        }}
      />
    </div>
  );
}

/** What was removed, and why the rest stays. */
function CleanupReport({ computer, on }: { computer: ScopeComputer; on: boolean }) {
  const { t } = useTranslation(["settings", "common"]);
  const { value: report, error } = useComputerSetting(worktreeCleanupResource, computer);
  if (error && on) {
    return (
      <p className="q-field-note" role="alert">
        {error.message}
      </p>
    );
  }
  if (!report) return null;
  const kept = on ? report.kept : [];
  return (
    <>
      {on ? (
        <p className="q-field-note" role="status">
          {report.checked_at
            ? t("worktrees.cleanup.checked", { when: formatRelativeTime(report.checked_at) })
            : t("worktrees.cleanup.notChecked")}
        </p>
      ) : null}
      {report.removed.length > 0 ? (
        <details>
          <summary>{t("worktrees.cleanup.removed", { count: report.removed.length })}</summary>
          {report.removed.map((row) => (
            <ReportRow
              key={`${row.path} ${row.removed_at}`}
              name={row.branch}
              title={row.title}
              path={row.path}
              text={t("worktrees.cleanup.removedAt", { when: formatRelativeTime(row.removed_at) })}
            />
          ))}
        </details>
      ) : null}
      {kept.length > 0 ? (
        <details>
          <summary>{t("worktrees.cleanup.kept", { count: kept.length })}</summary>
          {kept.map((row) => (
            <ReportRow
              key={row.path}
              name={row.branch ?? row.path.split(/[\\/]/).filter(Boolean).at(-1) ?? row.path}
              title={row.title}
              path={row.path}
              text={keptReason(row)}
            />
          ))}
        </details>
      ) : null}
    </>
  );
}

function ReportRow({
  name,
  title,
  path,
  text,
}: {
  name: string;
  title: string;
  path: string;
  text: string;
}) {
  return (
    <div className="q-field q-field-auto">
      <div className="lab">
        <div className="t q-mono" style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
          {name}
        </div>
        {title ? <div className="s">{title}</div> : null}
        <div className="s">{text}</div>
      </div>
      <div className="ctl q-wt-ctl">
        <MiddlePath path={path} />
      </div>
    </div>
  );
}
