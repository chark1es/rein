import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Button } from "@/components/ui/button";
import { SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import type { MemorySettingsUpdate, MemorySettings as Settings } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatDateTime, formatNumber } from "@/lib/i18n";
import { settingsPath } from "@/lib/settings";
import { navigate, pushToast } from "@/lib/store/appStore";
import { storageSize } from "./labels";
import { openMemory } from "./routes";
import {
  deleteAllMemory,
  exportMemory,
  loadMemorySettings,
  loadMemoryStats,
  saveMemorySettings,
  setMemoryEnabled,
  setProjectExcluded,
  useMemory,
  useMemoryProjects,
} from "./store";

const CORE_BUDGETS = [400, 800, 1200, 2000];
const RELEVANT_BUDGETS = [500, 1000, 1500, 3000];
const RETENTION_DAYS = [1, 7, 30, 90];
const ARCHIVE_DAYS = [30, 90, 180];

/** Keeps the saved value in a picker even when it is not one of the presets. */
function withCurrent(values: number[], current: number): number[] {
  return values.includes(current) ? values : [...values, current].sort((a, b) => a - b);
}

/** Settings → Labs → Memory: the switch, with what turning it off means. */
export function MemoryLabsGroup() {
  const { t } = useTranslation("memory");
  const supported = useMemory((state) => state.supported);
  const settings = useMemory((state) => state.settings);
  const saving = useMemory((state) => Boolean(state.pending.settings));
  const error = useMemory((state) => state.settingsError);
  useEffect(() => {
    void loadMemorySettings();
  }, []);
  if (supported === false) return null;
  const enabled = settings?.settings.enabled === true;
  return (
    <div className="q-group">
      <h2>{t("labs.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.switch")}</div>
          <div className="s">{t("labs.hint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={enabled}
            aria-label={t("labs.switch")}
            disabled={!settings || saving || settings.editable === false}
            onCheckedChange={() => void setMemoryEnabled(!enabled)}
          />
        </div>
      </div>
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
      <p className="q-field-note">{enabled ? t("labs.onNote") : t("labs.offNote")}</p>
    </div>
  );
}

/** Settings → Memory. */
export function MemorySettingsForm() {
  const { t } = useTranslation(["memory", "common"]);
  const supported = useMemory((state) => state.supported);
  const view = useMemory((state) => state.settings);
  const error = useMemory((state) => state.settingsError);

  useEffect(() => {
    void loadMemorySettings();
    void loadMemoryStats();
  }, []);

  if (supported === false) {
    return (
      <div className="q-form">
        <h1>{t("settings.title")}</h1>
        <p className="lead">{t("gate.unsupported.body")}</p>
      </div>
    );
  }
  return (
    <div className="q-form">
      <h1>{t("settings.title")}</h1>
      <p className="lead">{t("settings.lead")}</p>
      {error ? (
        <div className="q-banner err mb-4" role="alert">
          {errorWords(error).message}
        </div>
      ) : null}
      {view?.settings.enabled ? <OpenMemories /> : null}
      {!view ? (
        <div className="q-group">
          <SkeletonFields rows={3} control="switch" />
        </div>
      ) : (
        <Loaded settings={view.settings} editable={view.editable} />
      )}
      <Storage editable={view?.editable ?? false} />
    </div>
  );
}

/**
 * The way into the memory list. Memory has no button or tab of its own
 * (ADR-160), so this sits first on the page, above the settings.
 */
function OpenMemories() {
  const { t } = useTranslation("memory");
  return (
    <div className="q-group">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.open")}</div>
          <div className="s">{t("settings.openHint")}</div>
        </div>
        <div className="ctl">
          <Button variant="secondary" onClick={() => openMemory()}>
            {t("settings.openAction")}
          </Button>
        </div>
      </div>
    </div>
  );
}

function Loaded({ settings, editable }: { settings: Settings; editable: boolean }) {
  const { t } = useTranslation(["memory", "common"]);
  const projects = useMemoryProjects();
  const pending = useMemory((state) => state.pending);
  const saving = Boolean(pending.settings);
  const save = (update: MemorySettingsUpdate) => {
    void saveMemorySettings(update);
  };

  if (!settings.enabled) {
    return (
      <div className="q-group">
        <h2>{t("settings.offTitle")}</h2>
        <p className="desc">{t("settings.offBody")}</p>
        <Button
          variant="secondary"
          onClick={() =>
            navigate({ kind: "placeholder", surface: "settings", path: settingsPath("labs") })
          }
        >
          {t("gate.off.action")}
        </Button>
      </div>
    );
  }

  return (
    <>
      {editable ? null : <p className="q-field-note mb-4">{t("settings.readOnly")}</p>}
      <div className="q-group">
        <h2>{t("settings.retrieval")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.automatic")}</div>
            <div className="s">{t("settings.automaticHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={settings.automatic_retrieval}
              aria-label={t("settings.automatic")}
              disabled={!editable || saving}
              onCheckedChange={() => save({ automatic_retrieval: !settings.automatic_retrieval })}
            />
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.core")}</div>
            <div className="s">{t("settings.coreHint")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              className="q-mem-select"
              label={t("settings.core")}
              value={String(settings.core_budget_tokens)}
              disabled={!editable || saving || !settings.automatic_retrieval}
              options={withCurrent(CORE_BUDGETS, settings.core_budget_tokens).map((value) => ({
                value: String(value),
                label: t("settings.tokens", { count: value }),
              }))}
              onChange={(value) => save({ core_budget_tokens: Number(value) })}
            />
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.relevant")}</div>
            <div className="s">{t("settings.relevantHint")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              className="q-mem-select"
              label={t("settings.relevant")}
              value={String(settings.relevant_budget_tokens)}
              disabled={!editable || saving || !settings.automatic_retrieval}
              options={withCurrent(RELEVANT_BUDGETS, settings.relevant_budget_tokens).map(
                (value) => ({
                  value: String(value),
                  label: t("settings.tokens", { count: value }),
                }),
              )}
              onChange={(value) => save({ relevant_budget_tokens: Number(value) })}
            />
          </div>
        </div>
        <p className="q-field-note">{t("settings.budgetNote")}</p>
      </div>

      <div className="q-group">
        <h2>{t("settings.agents")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.review")}</div>
            <div className="s">{t("settings.reviewHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={settings.review_agent_project_memories}
              aria-label={t("settings.review")}
              disabled={!editable || saving}
              onCheckedChange={() =>
                save({ review_agent_project_memories: !settings.review_agent_project_memories })
              }
            />
          </div>
        </div>
        <p className="q-field-note">{t("settings.personalNote")}</p>
      </div>

      <div className="q-group">
        <h2>{t("settings.projects")}</h2>
        <p className="desc">{t("settings.projectsHint")}</p>
        {projects.length === 0 ? (
          <p className="q-field-note">{t("settings.noProjects")}</p>
        ) : (
          projects.map((project) => (
            <div className="q-field" key={project.key}>
              <div className="lab">
                <div className="t">{project.display_name}</div>
                <div className="s q-mem-path">
                  <span className="q-mono">{project.last_path}</span>
                  <span>{t("settings.projectCount", { count: project.memory_count })}</span>
                </div>
              </div>
              <div className="ctl">
                <Switch
                  checked={!project.excluded}
                  aria-label={t("settings.useIn", { project: project.display_name })}
                  disabled={!editable || Boolean(pending[`project:${project.key}`])}
                  onCheckedChange={() => void setProjectExcluded(project.key, !project.excluded)}
                />
              </div>
            </div>
          ))
        )}
      </div>

      <div className="q-group">
        <h2>{t("settings.retention")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.working")}</div>
            <div className="s">{t("settings.workingHint")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              className="q-mem-select"
              label={t("settings.working")}
              value={String(settings.working_retention_days)}
              disabled={!editable || saving}
              options={withCurrent(RETENTION_DAYS, settings.working_retention_days).map(
                (value) => ({ value: String(value), label: t("settings.days", { count: value }) }),
              )}
              onChange={(value) => save({ working_retention_days: Number(value) })}
            />
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.archive")}</div>
            <div className="s">{t("settings.archiveHint")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              className="q-mem-select"
              label={t("settings.archive")}
              value={
                settings.archive_unused_after_days === null
                  ? "never"
                  : String(settings.archive_unused_after_days)
              }
              disabled={!editable || saving}
              options={[
                { value: "never", label: t("settings.never") },
                ...withCurrent(ARCHIVE_DAYS, settings.archive_unused_after_days ?? 30).map(
                  (value) => ({
                    value: String(value),
                    label: t("settings.after", { count: value }),
                  }),
                ),
              ]}
              onChange={(value) =>
                save({ archive_unused_after_days: value === "never" ? null : Number(value) })
              }
            />
          </div>
        </div>
      </div>
    </>
  );
}

function Storage({ editable }: { editable: boolean }) {
  const { t } = useTranslation(["memory", "common"]);
  const stats = useMemory((state) => state.stats);
  const statsError = useMemory((state) => state.statsError);
  const deleting = useMemory((state) => Boolean(state.pending["delete-all"]));
  const [confirm, setConfirm] = useState(false);
  const [exporting, setExporting] = useState(false);

  const download = async () => {
    setExporting(true);
    try {
      const data = await exportMemory();
      const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `rein-memory-${data.exported_at.slice(0, 10)}.json`;
      anchor.rel = "noopener";
      document.body.append(anchor);
      anchor.click();
      anchor.remove();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setExporting(false);
    }
  };

  return (
    <div className="q-group">
      <h2>{t("settings.storage")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.onDisk")}</div>
          <div className="s">
            {stats
              ? t("settings.counts", {
                  active: formatNumber(stats.active),
                  suggested: formatNumber(stats.suggested),
                  archived: formatNumber(stats.archived + stats.superseded),
                })
              : statsError
                ? errorWords(statsError).message
                : t("loading")}
          </div>
        </div>
        <div className="ctl q-num">
          {stats ? storageSize(stats.storage_bytes, formatNumber) : null}
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.export")}</div>
          <div className="s">{t("settings.exportHint")}</div>
        </div>
        <div className="ctl">
          <Button
            variant="secondary"
            disabled={!editable || exporting}
            aria-busy={exporting || undefined}
            onClick={() => void download()}
          >
            {t("settings.exportAction")}
          </Button>
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.deleteAll")}</div>
          <div className="s">{t("settings.deleteAllHint")}</div>
        </div>
        <div className="ctl">
          <Button
            variant="destructive"
            disabled={!editable || deleting}
            onClick={() => setConfirm(true)}
          >
            {t("settings.deleteAllAction")}
          </Button>
        </div>
      </div>
      {stats?.last_error ? (
        <p className="q-field-note">
          {t("settings.lastError", {
            error: stats.last_error,
            when: stats.last_error_at ? formatDateTime(stats.last_error_at) : "",
          })}
        </p>
      ) : null}
      <ConfirmDialog
        open={confirm}
        title={t("settings.deleteAllTitle")}
        description={t("settings.deleteAllBody")}
        confirmLabel={t("settings.deleteAllAction")}
        onOpenChange={setConfirm}
        onConfirm={() => {
          deleteAllMemory({ kind: "all" })
            .then((count) =>
              pushToast({ title: t("settings.deleted", { count }), variant: "success" }),
            )
            .catch((error) =>
              pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" }),
            );
        }}
      />
    </div>
  );
}
