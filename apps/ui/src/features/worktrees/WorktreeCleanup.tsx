import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { useComputerSetting } from "@/features/settingsScope/resource";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import type { ProtoError, WorktreeCleanupReport } from "@/gen";
import { useVisibleInterval } from "@/hooks/use-visible-interval";
import { formatRelativeTime } from "@/lib/i18n/durations";
import {
  cleanupDayOptions,
  cleanupNeedsConfirmation,
  keptReason,
  worktreeCleanupResource,
} from "./cleanup";
import { MiddlePath } from "./WorktreePath";
import { worktreeSettingsResource } from "./worktreeStore";

const OFF = "off";

/** How often the page looks for the first check's report. */
const FIRST_CHECK_POLL_MS = 60_000;

/**
 * Settings → Worktrees → Clean up finished worktrees (ADR-267): off until a
 * person chooses a number of days on this computer. A daemon too old for it
 * leaves it out of its settings, and nothing is offered.
 */
export function WorktreeCleanup({ computer }: { computer: ScopeComputer }) {
  const { value, saving, save } = useComputerSetting(worktreeSettingsResource, computer);
  if (!value?.cleanup) return null;
  return (
    <CleanupSetting
      computer={computer}
      days={value.cleanup.after_days}
      saving={saving}
      onSave={(after_days) => save({ cleanup: { after_days } })}
    />
  );
}

function CleanupSetting({
  computer,
  days,
  saving,
  onSave,
}: {
  computer: ScopeComputer;
  /** `null` while it is off. */
  days: number | null;
  saving: boolean;
  onSave: (days: number | null) => Promise<boolean>;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const report = useComputerSetting(worktreeCleanupResource, computer);
  const [confirming, setConfirming] = useState<number | null>(null);
  /** The days the question is about, still said while it closes. */
  const [asked, setAsked] = useState(1);
  // The first check comes minutes after the setting: looked for until then.
  useVisibleInterval(
    report.reload,
    FIRST_CHECK_POLL_MS,
    days !== null && report.value !== null && !report.value.checked_at,
  );
  const choose = (next: number | null) =>
    void onSave(next).then((saved) => {
      if (saved) report.reload();
    });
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
              if (next !== null && cleanupNeedsConfirmation(days, next)) {
                setAsked(next);
                setConfirming(next);
              } else choose(next);
            }}
          />
        </div>
      </div>
      <CleanupReport report={report.value} error={report.error} on={days !== null} />
      <ConfirmDialog
        open={confirming !== null}
        title={t("worktrees.cleanup.confirmTitle", { computer: computer.name })}
        description={t("worktrees.cleanup.confirm", { count: asked })}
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
function CleanupReport({
  report,
  error,
  on,
}: {
  report: WorktreeCleanupReport | null;
  error: ProtoError | null;
  on: boolean;
}) {
  const { t } = useTranslation(["settings", "common"]);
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
