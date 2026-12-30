import { SwapText } from "@/components/common/SwapLabel";
import "@/styles/memory.css";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Button } from "@/components/ui/button";
import { LoadingAnnouncement, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  type FieldSpec,
  loadScoped,
  type ScopedSettings,
  useComputerSetting,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import { type ScopeComputer, useResolvedSettingsScope } from "@/features/settingsScope/scope";
import { useReadWhileOnline } from "@/features/settingsScope/sectionLink";
import type {
  MemoryDeleteScope,
  MemorySettingsUpdate,
  MemoryStats,
  ProtoError,
  MemorySettings as Settings,
} from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatDateTime, formatNumber } from "@/lib/i18n";
import { settingsPath } from "@/lib/settings";
import { connectedMachines, navigate, pushToast, useApp } from "@/lib/store/appStore";
import { AutoMemoryField, AutoMemoryQuestion } from "./AutoMemoryPrompt";
import { memorySettingsResource, type ScopedMemorySettings, setMemoryEnabled } from "./changes";
import { storageSize } from "./labels";
import { MemoryTransferRows } from "./MemoryTransfer";
import { openMemory } from "./routes";
import { loadMemorySettings, sendMemoryTo, useMemory } from "./store";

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
  // Labs is this device's page, but memory is a setting of the computer in
  // front: named while more than one is connected (ADR-159).
  const frontName = useApp((state) =>
    connectedMachines(state).length > 1 && state.focus
      ? machineName(state.focus, state.machines[state.focus]?.name)
      : null,
  );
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
    <div className="q-lab">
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
      <p className="q-field-note">
        <SwapText texts={[t("labs.offNote"), t("labs.onNote")]} on={enabled} />
      </p>
      {frontName ? (
        <p className="q-field-note">{t("labs.onComputer", { computer: frontName })}</p>
      ) : null}
      <AutoMemoryQuestion />
    </div>
  );
}

/**
 * Memory settings, where this device may change them (admin scope) and
 * memory is on: a computer with memory off is named and keeps its own.
 */
const MEMORY_FIELD: FieldSpec<ScopedMemorySettings> = {
  editable: (value) => value.editable,
  uses: (value) => value.enabled,
};

/** The retrieval budgets: only where memory is on and sends memories by itself. */
const BUDGET_FIELD: FieldSpec<ScopedMemorySettings> = {
  editable: (value) => value.editable,
  uses: (value) => value.enabled && value.automatic_retrieval,
};

/**
 * Settings → Memory (ADR-159). Retrieval, budgets, review and retention are
 * settings every computer has, edited together under All computers; which
 * projects use memory and what is stored are each computer's own.
 */
export function MemorySettingsForm() {
  const { t } = useTranslation(["memory", "common"]);
  // Only computers that let this device change memory settings are written.
  const scoped = useScopedSettings(memorySettingsResource, MEMORY_FIELD);
  const budgets = useScopedSettings(memorySettingsResource, BUDGET_FIELD);
  const view = scoped.value;
  // Memory is off on every computer that answered: the page says so.
  const allOff = !view && !scoped.loading && scoped.unused.length > 0;

  return (
    <div className="q-form">
      <h1>{t("settings.title")}</h1>
      <p className="lead">{t("settings.lead")}</p>
      {scoped.error ? (
        <div className="q-banner err mb-4" role="alert">
          {errorWords(scoped.error).message}
        </div>
      ) : null}
      {/* The memory list is the computer in front's (ADR-166). */}
      {view?.enabled ? <OpenMemories /> : null}
      <OutdatedNote
        computers={scoped.outdated}
        unreadable={scoped.unreadable}
        readOnly={scoped.canEdit ? scoped.readOnly : []}
        unused={view ? scoped.unused : []}
      />
      {scoped.writable.length === 0 ? null : allOff ? (
        <MemoryOff />
      ) : !view ? (
        scoped.error ? null : (
          <div className="q-group">
            <SkeletonFields rows={3} control="switch" />
          </div>
        )
      ) : (
        <Loaded
          settings={view}
          editable={scoped.canEdit}
          saving={scoped.saving}
          mixed={scoped.mixed}
          // The page only sends concrete values, never a null "leave as is".
          save={(update) => void scoped.save(update as Partial<ScopedMemorySettings>)}
          budgets={budgets}
          memoryOff={scoped.unused}
        />
      )}
      {/* Each computer's own part waits for the settings above it, whose size
          depends on whether memory is on at all. */}
      {scoped.loading ? null : (
        <EachComputer>{(part) => <ComputerMemory part={part} />}</EachComputer>
      )}
      <AutoMemoryQuestion />
    </div>
  );
}

/**
 * The way into the memory list. Memory has no button or tab of its own
 * (ADR-166), so this sits first on the page, above the settings.
 */
function OpenMemories() {
  const { t } = useTranslation("memory");
  // The memory list is the computer in front's: offered only while it is in
  // the scope, and named while there are others (ADR-159).
  const scope = useResolvedSettingsScope();
  const front = scope.targets.find((computer) => computer.front) ?? null;
  if (!front) return null;
  const many = scope.computers.length > 1;
  return (
    <div className="q-group">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.open")}</div>
          <div className="s">
            {many ? t("settings.openHintOn", { computer: front.name }) : t("settings.openHint")}
          </div>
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

/** Memory is off: where to turn it on. */
function MemoryOff() {
  const { t } = useTranslation(["memory", "common"]);
  return (
    <div className="q-group">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.offTitle")}</div>
          <div className="s">{t("settings.offBody")}</div>
        </div>
        <div className="ctl">
          <Button
            variant="secondary"
            onClick={() =>
              navigate({ kind: "placeholder", surface: "settings", path: settingsPath("labs") })
            }
          >
            {t("gate.off.action")}
          </Button>
        </div>
      </div>
    </div>
  );
}

function Loaded({
  settings,
  editable,
  saving,
  mixed,
  save,
  budgets,
  memoryOff,
}: {
  settings: Settings;
  editable: boolean;
  saving: boolean;
  mixed: (pick: (value: ScopedMemorySettings) => unknown) => boolean;
  save: (update: MemorySettingsUpdate) => void;
  /** The retrieval budgets' own computers: those with automatic retrieval on. */
  budgets: ScopedSettings<ScopedMemorySettings>;
  /** Computers with memory off, named once at the top of the page. */
  memoryOff: readonly ScopeComputer[];
}) {
  const { t } = useTranslation(["memory", "common"]);
  /** "Mixed" before a control the computers in scope disagree on. */
  const differs = (field: keyof Settings) =>
    mixed((value) => value[field]) ? <MixedLabel /> : null;
  // The budgets show the values of the computers that use them, and are off
  // only while none does.
  const budgetValue = budgets.value ?? settings;
  const budgetsOn = budgets.targets.length > 0;
  const budgetDiffers = (field: keyof Settings) =>
    budgets.mixed((value) => value[field]) ? <MixedLabel /> : null;
  const saveBudget = (update: MemorySettingsUpdate) =>
    void budgets.save(update as Partial<ScopedMemorySettings>);

  if (!settings.enabled) return <MemoryOff />;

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
            {differs("automatic_retrieval")}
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
            {budgetDiffers("core_budget_tokens")}
            <ChipSelect
              className="q-mem-select"
              label={t("settings.core")}
              value={String(budgetValue.core_budget_tokens)}
              disabled={!editable || budgets.saving || !budgetsOn}
              options={withCurrent(CORE_BUDGETS, budgetValue.core_budget_tokens).map((value) => ({
                value: String(value),
                label: t("settings.tokens", { count: value }),
              }))}
              onChange={(value) => saveBudget({ core_budget_tokens: Number(value) })}
            />
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.relevant")}</div>
            <div className="s">{t("settings.relevantHint")}</div>
          </div>
          <div className="ctl">
            {budgetDiffers("relevant_budget_tokens")}
            <ChipSelect
              className="q-mem-select"
              label={t("settings.relevant")}
              value={String(budgetValue.relevant_budget_tokens)}
              disabled={!editable || budgets.saving || !budgetsOn}
              options={withCurrent(RELEVANT_BUDGETS, budgetValue.relevant_budget_tokens).map(
                (value) => ({
                  value: String(value),
                  label: t("settings.tokens", { count: value }),
                }),
              )}
              onChange={(value) => saveBudget({ relevant_budget_tokens: Number(value) })}
            />
          </div>
        </div>
        {budgetsOn ? (
          <OutdatedNote
            computers={[]}
            unused={budgets.unused.filter(
              (computer) => !memoryOff.some((off) => off.key === computer.key),
            )}
          />
        ) : null}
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
            {differs("review_agent_project_memories")}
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
        <h2>{t("settings.retention")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("settings.working")}</div>
            <div className="s">{t("settings.workingHint")}</div>
          </div>
          <div className="ctl">
            {differs("working_retention_days")}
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
            {differs("archive_unused_after_days")}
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

/** One computer's memory: which of its projects use it, and what it stores. */
function ComputerMemory({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["memory", "common"]);
  const { value } = useComputerSetting(memorySettingsResource, part.computer);
  const [pending, setPending] = useState<Record<string, boolean>>({});
  if (!value) return null;
  const editable = value.editable;
  const projects = value.projects;
  const setProjectExcluded = async (key: string, excluded: boolean) => {
    setPending((now) => ({ ...now, [`project:${key}`]: true }));
    try {
      await sendMemoryTo(part.client, { type: "set_project_excluded", key, excluded });
      await loadScoped(memorySettingsResource, part.computer.key);
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setPending((now) => ({ ...now, [`project:${key}`]: false }));
    }
  };
  return (
    <>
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

      {value.enabled ? (
        <div className="q-group">
          <h2>{t("autoMemory.group")}</h2>
          <AutoMemoryField
            value={value.replace_claude_auto_memory === true}
            editable={editable}
            onChange={async (next) => {
              try {
                await sendMemoryTo(part.client, {
                  type: "set_settings",
                  update: { replace_claude_auto_memory: next },
                });
                await loadScoped(memorySettingsResource, part.computer.key);
              } catch (error) {
                pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
              }
            }}
          />
        </div>
      ) : null}

      <Storage
        client={part.client}
        editable={editable}
        computer={part.computer.key}
        computerName={part.computer.name}
        memoryOn={value.enabled}
      />
    </>
  );
}

function Storage({
  client,
  editable,
  computer,
  computerName,
  memoryOn,
}: {
  client: ReinClient;
  editable: boolean;
  computer: string;
  computerName: string;
  memoryOn: boolean;
}) {
  const { t } = useTranslation(["memory", "common"]);
  const counts = (active: number, suggested: number, archived: number) =>
    t("settings.counts", {
      active: formatNumber(active),
      suggested: formatNumber(suggested),
      archived: formatNumber(archived),
    });
  const [stats, setStats] = useState<MemoryStats | null>(null);
  const [statsError, setStatsError] = useState<ProtoError | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const loadStats = useCallback(async () => {
    try {
      const body = await sendMemoryTo(client, { type: "stats" });
      if (body.type === "memory_stats") {
        setStats(body.stats);
        setStatsError(null);
      }
    } catch (error) {
      setStatsError(toProtoError(error));
    }
  }, [client]);
  useReadWhileOnline(loadStats);
  const deleteAllMemory = async (scope: MemoryDeleteScope) => {
    setDeleting(true);
    try {
      const body = await sendMemoryTo(client, { type: "delete_all", scope });
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
      if (body.type !== "memory_deleted") throw new Error(body.type);
      void loadStats();
      void loadScoped(memorySettingsResource, computer);
      return body.count;
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div className="q-group">
      <h2>{t("settings.storage")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.onDisk")}</div>
          <div className="s">
            {/* The room of the counts, which wrap on a phone, before they are read. */}
            <SwapText
              texts={[
                stats
                  ? counts(stats.active, stats.suggested, stats.archived + stats.superseded)
                  : statsError
                    ? errorWords(statsError).message
                    : "",
                counts(100, 10, 10),
              ]}
              on={0}
            />
            {stats || statsError ? null : <LoadingAnnouncement label={t("loading")} />}
          </div>
        </div>
        <div className="ctl q-num">
          {stats ? storageSize(stats.storage_bytes, formatNumber) : "\u00a0"}
        </div>
      </div>
      <MemoryTransferRows
        client={client}
        computer={computerName}
        editable={editable}
        memoryOn={memoryOn}
        onImported={() => {
          void loadStats();
          void loadScoped(memorySettingsResource, computer);
        }}
      />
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
