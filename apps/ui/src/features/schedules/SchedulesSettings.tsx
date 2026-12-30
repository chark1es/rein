import {
  CopyIcon,
  HistoryIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  RotateCwIcon,
  Trash2Icon,
} from "lucide-react";
import { createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel } from "@/components/common/SwapLabel";
import { SuggestInput } from "@/components/ui/autocomplete";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { LoadingState, Skeleton, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  frontHarnessStore,
  type HarnessStore,
  useHarnessStoreOf,
} from "@/features/harnesses/harnessStore";
import { keptEffort } from "@/features/models/effortChoice";
import { ModelField, type RemoteModels } from "@/features/models/ModelField";
import {
  agentNamesNoModels,
  isNativeList,
  modelToSend,
  useModelChoice,
} from "@/features/models/modelChoice";
import { catalogKey, detectedModel, useModels } from "@/features/models/modelStore";
import { useProjects } from "@/features/projects/store";
import {
  EachComputer,
  type SettingsComputer,
  storeForComputer,
} from "@/features/settingsScope/ScopedPage";
import { type ComputerModels, computerModels } from "@/features/subagents/remoteSubagents";
import type {
  HarnessKind,
  HarnessModelCatalog,
  Project,
  ScheduleDraft,
  ScheduleRun,
  ScheduleTask,
  ScheduleTaskId,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { frameMachine, onScheduleFrame } from "@/lib/client/frames";
import { HARNESS_LABELS, harnessLabel } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { HARNESS_DEFAULT_MODEL } from "@/lib/models";
import { clientFor, getState, openThread, pushToast, sliceFor, useApp } from "@/lib/store/appStore";
import { type MachineKey, scopedThreadId } from "@/lib/store/machines";
import {
  effortLabel,
  isDefaultModelChoice,
  MODE_CHOICES,
  modelEffortsOf,
  newThreadFastSupported,
  threadEffortChoices,
} from "@/lib/threadControls";
import {
  createSchedulesStore,
  DESTINATIONS,
  type DraftPart,
  describeDestination,
  describeParts,
  describeRun,
  describeSchedule,
  destinationHint,
  draftOf,
  draftToSave,
  effortKnown,
  emptyDraft,
  filteredText,
  followTask,
  formatDateTime,
  formFor,
  frontSchedulesStore,
  localTimezone,
  nextRunText,
  outcomeWord,
  placeholderHint,
  SCHEDULE_KINDS,
  type ScheduleFormErrors,
  type ScheduleKind,
  type SchedulesStore,
  savedFilters,
  scheduleKindLabel,
  scheduleNotice,
  unitLabel,
  validateDraft,
  WEBHOOK_PLACEHOLDERS,
  WEEKDAYS,
  weekdayName,
  withKind,
} from "./index";
import { WebhookFilters } from "./WebhookFilters";

/**
 * The computer whose tasks this part of the page shows (ADR-159): each
 * computer's section provides its own store; outside one it is the computer
 * in front's.
 */
const SchedulesStoreContext = createContext<SchedulesStore | null>(null);

/** The computer a task editor writes to, with its own harness store. */
const ScheduleComputerContext = createContext<{
  key: MachineKey;
  front: boolean;
  /** Whether a save can be sent now; the editor stays open either way. */
  online: boolean;
  /** Reconnecting for less than the pages' grace. */
  waiting: boolean;
  harnesses: HarnessStore;
} | null>(null);

const NO_PROJECTS: Project[] = [];

/** The effort picker's value for no level; a level is `level:<name>`. */
const EFFORT_UNSET = "unset";

function useSchedulesStore(): SchedulesStore {
  return useContext(SchedulesStoreContext) ?? frontSchedulesStore;
}

/** A row's error line under a field. */
function FieldError({ message }: { message?: string | undefined }) {
  if (!message) return null;
  return (
    <div className="s" role="alert" style={{ color: "var(--danger)" }}>
      {message}
    </div>
  );
}

/** The schedule-specific fields of the editor. */
function ScheduleFields({
  draft,
  error,
  onChange,
}: {
  draft: ScheduleDraft;
  error?: string | undefined;
  onChange: (schedule: ScheduleDraft["schedule"]) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const schedule = draft.schedule;
  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("schedules.editor.when")}</div>
          <FieldError message={error} />
        </div>
        <div className="ctl">
          <ChipSelect<ScheduleKind>
            label={t("schedules.editor.schedule")}
            value={schedule.kind}
            className="w-37.5"
            options={SCHEDULE_KINDS.map((kind) => ({
              value: kind,
              label: scheduleKindLabel(kind),
            }))}
            onChange={(kind) => onChange(withKind(draft, kind).schedule)}
          />
        </div>
      </div>

      {schedule.kind === "once" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("schedules.editor.dateTime")}</div>
          </div>
          <div className="ctl">
            <input
              className="q-input"
              type="date"
              aria-label={t("schedules.editor.date")}
              value={schedule.date}
              onChange={(event) => onChange({ ...schedule, date: event.target.value })}
            />
            <input
              className="q-input"
              type="time"
              aria-label={t("schedules.editor.time")}
              value={schedule.time}
              onChange={(event) => onChange({ ...schedule, time: event.target.value })}
            />
          </div>
        </div>
      ) : null}

      {schedule.kind === "every" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("schedules.editor.interval")}</div>
          </div>
          <div className="ctl">
            <input
              className="q-input"
              type="number"
              min={1}
              max={10080}
              aria-label={t("schedules.editor.intervalCount")}
              value={schedule.count}
              onChange={(event) =>
                onChange({ ...schedule, count: Number(event.target.value) || 1 })
              }
              style={{ width: 80 }}
            />
            <ChipSelect<"minutes" | "hours">
              label={t("schedules.editor.intervalUnit")}
              value={schedule.unit}
              className="w-27.5"
              options={[
                { value: "minutes", label: unitLabel("minutes") },
                { value: "hours", label: unitLabel("hours") },
              ]}
              onChange={(unit) => onChange({ ...schedule, unit })}
            />
          </div>
        </div>
      ) : null}

      {schedule.kind === "daily" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("schedules.editor.time")}</div>
          </div>
          <div className="ctl">
            <input
              className="q-input"
              type="time"
              aria-label={t("schedules.editor.dailyTime")}
              value={schedule.time}
              onChange={(event) => onChange({ ...schedule, time: event.target.value })}
            />
          </div>
        </div>
      ) : null}

      {schedule.kind === "weekly" ? (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("schedules.editor.days")}</div>
            </div>
            <div className="ctl" style={{ flexWrap: "wrap", justifyContent: "flex-end" }}>
              {WEEKDAYS.map((day) => {
                const on = schedule.days.includes(day);
                return (
                  <button
                    key={day}
                    type="button"
                    className={`q-btn ${on ? "secondary" : "ghost"}`}
                    aria-pressed={on}
                    aria-label={weekdayName(day, "long")}
                    style={{ minWidth: 42, height: 26 }}
                    onClick={() =>
                      onChange({
                        ...schedule,
                        days: on
                          ? schedule.days.filter((value) => value !== day)
                          : [...schedule.days, day].sort((left, right) => left - right),
                      })
                    }
                  >
                    {weekdayName(day, "short")}
                  </button>
                );
              })}
            </div>
          </div>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("schedules.editor.time")}</div>
            </div>
            <div className="ctl">
              <input
                className="q-input"
                type="time"
                aria-label={t("schedules.editor.weeklyTime")}
                value={schedule.time}
                onChange={(event) => onChange({ ...schedule, time: event.target.value })}
              />
            </div>
          </div>
        </>
      ) : null}

      {schedule.kind === "cron" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("schedules.editor.cron")}</div>
            <div className="s">{t("schedules.editor.cronHint")}</div>
          </div>
          <div className="ctl">
            <input
              className="q-input q-mono"
              aria-label={t("schedules.editor.cron")}
              placeholder="0 9 * * *"
              value={schedule.expression}
              onChange={(event) => onChange({ ...schedule, expression: event.target.value })}
              style={{ width: 210 }}
            />
          </div>
        </div>
      ) : null}
    </>
  );
}

/** The webhook URL, copy and rotate controls. */
function WebhookPanel({ task }: { task: ScheduleTask | null }) {
  const schedules = useSchedulesStore();
  const { t } = useTranslation(["settings", "common"]);
  const live = schedules.useSchedules((state) =>
    task ? (state.tasks.find((entry) => entry.task_id === task.task_id) ?? task) : null,
  );
  const path = schedules.useSchedules((state) =>
    task ? (state.webhookPaths[task.task_id] ?? null) : null,
  );
  const loading = schedules.useSchedules((state) =>
    task ? state.webhookPathLoading === task.task_id : false,
  );
  const revealError = schedules.useSchedules((state) =>
    task && state.webhookPathError?.task_id === task.task_id
      ? state.webhookPathError.message
      : null,
  );
  const [rotating, setRotating] = useState(false);
  const hasPath = live?.webhook_path_set ?? false;

  // The list never carries the secret; ask for it when the panel opens.
  const taskId = task?.task_id ?? null;
  useEffect(() => {
    if (!taskId) return;
    void schedules.loadScheduleWebhookUrl(taskId);
  }, [taskId, schedules]);

  const copy = async () => {
    if (!path) return;
    try {
      await navigator.clipboard.writeText(path);
      pushToast({ title: i18n.t("settings:schedules.webhook.copied"), variant: "success" });
    } catch {
      pushToast({ title: i18n.t("settings:schedules.webhook.copyFailed"), variant: "error" });
    }
  };
  return (
    <>
      <div className="q-field q-field-auto">
        <div className="lab">
          <div className="t">{t("schedules.webhook.path")}</div>
          <div className="s">
            {!live
              ? t("schedules.webhook.saveFirst")
              : hasPath
                ? t("schedules.webhook.secret")
                : t("schedules.webhook.none")}
          </div>
          {revealError ? (
            <div className="s" role="alert">
              {revealError}
            </div>
          ) : null}
        </div>
        <div className="ctl">
          <span className="q-mono q-muted" title={path ?? undefined} style={{ maxWidth: 360 }}>
            {path ??
              (hasPath && loading ? (
                <LoadingState inline label={t("common:loading")}>
                  <Skeleton width={220} height={10} />
                </LoadingState>
              ) : revealError ? (
                t("schedules.webhook.unavailable")
              ) : hasPath ? (
                t("schedules.webhook.hidden")
              ) : (
                "—"
              ))}
          </span>
          <button
            type="button"
            className="q-btn ghost"
            disabled={!path}
            aria-label={t("schedules.webhook.copyLabel")}
            onClick={() => void copy()}
          >
            <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("common:copy")}
          </button>
          <button
            type="button"
            className="q-btn secondary"
            disabled={!live || rotating}
            onClick={() => {
              if (!live) return;
              setRotating(true);
              void schedules.rotateScheduleWebhook(live.task_id).finally(() => setRotating(false));
            }}
          >
            <RotateCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <SwapLabel
              labels={[t("schedules.webhook.rotate"), t("schedules.webhook.rotating")]}
              on={rotating}
            />
          </button>
        </div>
      </div>
      <div className="q-field q-field-block">
        <div className="lab">
          <div className="t">{t("schedules.webhook.placeholders")}</div>
          <div className="s">{t("schedules.webhook.placeholdersHint")}</div>
        </div>
        <div className="ctl" style={{ flexDirection: "column", alignItems: "stretch", gap: 4 }}>
          {WEBHOOK_PLACEHOLDERS.map((entry) => (
            <div key={entry.token} style={{ display: "flex", gap: 10 }}>
              <span className="q-mono" style={{ minWidth: 132 }}>
                {entry.token}
              </span>
              <span className="q-muted">{placeholderHint(entry)}</span>
            </div>
          ))}
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="s">{t("schedules.webhook.tunnel")}</div>
        </div>
      </div>
    </>
  );
}

/**
 * The editor for a new or existing task, for as long as it is open: mounted
 * again it is another session, also for the same task.
 */
function ScheduleEditor({
  task,
  host,
  timezone,
  onClose,
  onSaved,
}: {
  task: ScheduleTask | null;
  host: string;
  timezone: string;
  onClose: () => void;
  /** A save came through; `done` when nothing was written since it was sent. */
  onSaved: (saved: ScheduleTask, done: boolean) => void;
}) {
  const schedules = useSchedulesStore();
  const { t } = useTranslation(["settings", "common", "dialogs"]);
  // The task as the list has it: changed on another device, or beside this form.
  const live = schedules.useSchedules((state) =>
    task ? (state.tasks.find((entry) => entry.task_id === task.task_id) ?? task) : null,
  );
  const [followed, setFollowed] = useState(live);
  const [form, setForm] = useState(() =>
    formFor(live ? draftOf(live) : emptyDraft(host, timezone)),
  );
  if (live && live !== followed) {
    setFollowed(live);
    setForm(followTask(form, draftOf(live)));
  }
  const { base, draft } = form;
  // Counts what the person changed, so a save knows whether it is still all of it.
  const changes = useRef(0);
  const patch = (next: Partial<ScheduleDraft>) => {
    changes.current += 1;
    setKept(false);
    setForm((current) => ({ ...current, draft: { ...current.draft, ...next } }));
  };
  const [errors, setErrors] = useState<ScheduleFormErrors>({});
  // What was changed here and elsewhere, and the task the person was told that of.
  const [conflict, setConflict] = useState<{ parts: DraftPart[]; now: ScheduleDraft } | null>(null);
  /** A save came back while more was being written: the editor stayed open. */
  const [kept, setKept] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const saving = schedules.useSchedules((state) => state.saving);
  // The section's own computer: its harnesses, agents, models and projects
  // (ADR-159), never the computer in front's.
  const on = useContext(ScheduleComputerContext);
  // Said only once the scope bar says it too, not for a blip.
  const offline = on !== null && !on.online && !on.waiting;
  const harnessStore = on?.harnesses ?? frontHarnessStore;
  const harnessesLoaded = harnessStore.useHarnesses((state) => state.loaded);
  const harnessRows = harnessStore.useHarnesses((state) => state.rows);
  const agents = harnessStore.useHarnesses((state) => state.agents);
  const projects = useProjects((state) =>
    on && !on.front ? (state.byMachine[on.key]?.projects ?? NO_PROJECTS) : state.projects,
  );
  // Only an installed harness (or a configured agent whose command was found)
  // can be chosen. Nothing counts as installed until detection answers.
  const harnesses = useMemo(
    () =>
      harnessesLoaded
        ? harnessRows
            .filter((row) => row.installed !== null)
            .map((row) => row.harness)
            .filter((kind): kind is HarnessKind => kind !== "acp")
        : [],
    [harnessesLoaded, harnessRows],
  );
  const harnessInstalled =
    draft.harness === "acp"
      ? agents.some((agent) => agent.id === draft.agent_id && agent.installed)
      : harnesses.includes(draft.harness);
  // A stored task keeps the harness it was saved with even when it is no
  // longer installed (it is shown, disabled, below); a new task moves to the
  // first installed harness instead of starting on one that is missing.
  const firstInstalled = harnesses[0];
  useEffect(() => {
    if (task || harnessInstalled || !firstInstalled) return;
    setForm((current) => ({
      ...current,
      draft: { ...current.draft, harness: firstInstalled, agent_id: null },
    }));
  }, [task, harnessInstalled, firstInstalled]);

  useEffect(() => {
    void harnessStore.loadHarnessVersions();
    void harnessStore.loadAcpAgents();
  }, [harnessStore]);

  const agentId = draft.harness === "acp" ? draft.agent_id : null;
  // Another computer's model list, read from it; the front's is in the model store.
  const remote = on && !on.front ? on.key : null;
  // `undefined` while it is read, `null` when the read failed.
  const [remoteModels, setRemoteModels] = useState<ComputerModels | null | undefined>(undefined);
  // Each read of that computer's list, Refresh's included, bumps this.
  const [remoteRead, setRemoteRead] = useState<{ n: number; refresh: boolean }>({
    n: 0,
    refresh: false,
  });
  useEffect(() => {
    if (remote === null) return;
    let live = true;
    if (!remoteRead.refresh) setRemoteModels(undefined);
    // A configured ACP agent has its own list: switching agents reads again.
    void computerModels(remote, draft.harness, agentId, { refresh: remoteRead.refresh }).then(
      (answer) => {
        if (live) setRemoteModels(answer);
      },
    );
    return () => {
      live = false;
    };
  }, [remote, draft.harness, agentId, remoteRead]);
  // That computer's detection events reach only its own app: while its list
  // is still being detected, it is read again here.
  const remoteDetecting =
    remoteModels?.catalog?.status === "detecting" || remoteModels?.catalog?.refreshing === true;
  // biome-ignore lint/correctness/useExhaustiveDependencies: each answer still detecting schedules the next read.
  useEffect(() => {
    if (!remoteDetecting) return;
    const timer = setTimeout(
      () => setRemoteRead((read) => ({ n: read.n + 1, refresh: false })),
      2000,
    );
    return () => clearTimeout(timer);
  }, [remoteDetecting, remoteModels]);
  const remoteList: RemoteModels | null =
    remote === null
      ? null
      : {
          computer: remote,
          // A computer whose reply has no list for it lists no models.
          catalog: remoteModels
            ? (remoteModels.catalog ??
              ({
                harness: draft.harness,
                status: "ready",
                models: remoteModels.models,
                source: remoteModels.source,
                fetched_at: null,
              } as HarnessModelCatalog))
            : undefined,
          failed: remoteModels === null,
          refresh: () => setRemoteRead((read) => ({ n: read.n + 1, refresh: true })),
        };
  // A new task starts on the harness's (or agent's) own default as the daemon
  // detected it and follows that list until the person picks or types a
  // model; a stored task keeps its model while it keeps its harness.
  const frontCatalog = useModels((state) => state.catalogs[catalogKey(draft.harness, agentId)]);
  const catalog =
    remote === null
      ? frontCatalog
      : remoteModels
        ? (remoteModels.catalog ??
          ({ models: remoteModels.models, source: remoteModels.source } as HarnessModelCatalog))
        : undefined;
  // The model a stored task keeps while it keeps its harness and agent.
  const stored =
    task && base.harness === draft.harness && base.agent_id === agentId ? base.model : null;
  const {
    model,
    picked: modelPicked,
    pick: pickModel,
  } = useModelChoice(
    draft.harness,
    agentId,
    `${form.agentTaken}|${draft.harness}|${agentId ?? ""}`,
    stored,
    remote === null ? null : (remoteModels?.models ?? []),
  );
  // A configured agent that names no models picks its own, as on the
  // new-thread form: the task runs with no model.
  const agent = agentId ? agents.find((entry) => entry.id === agentId) : undefined;
  const agentPicksModel =
    agent?.installed === true && agent.models.length === 0 && agentNamesNoModels(catalog);
  const canSetEffort = schedules.useSchedules((state) => effortKnown(state.tasks));
  // An older daemon would drop the filters and run for every delivery.
  const canFilter =
    draft.schedule.kind === "webhook" && clientFor(on?.key ?? null)?.scheduleFilters === true;
  // The levels the chosen model offers. A stored task's own level stays on
  // offer while it keeps its model, even before (or without) that list.
  const models = catalog?.models ?? [];
  const offeredEfforts = threadEffortChoices(
    draft.harness,
    undefined,
    modelEffortsOf(detectedModel(models, model.trim())),
    isDefaultModelChoice(model, models) ? agent?.efforts : undefined,
  );
  const storedEffort = stored === model ? base.reasoning_effort : null;
  const efforts =
    storedEffort && !keptEffort(storedEffort, offeredEfforts)
      ? [storedEffort, ...offeredEfforts]
      : offeredEfforts;
  const effort = keptEffort(draft.reasoning_effort || null, efforts);
  // Fast belongs to the model: only a thread that ran it can say it has the
  // tier. A chosen Fast shows without that too, so it can be turned off.
  const threads = useApp((state) => sliceFor(on?.key ?? null, state)?.threads);
  const fastOffered =
    draft.fast === true ||
    newThreadFastSupported(draft.harness, draft.host, model, Object.values(threads ?? {}));
  const save = async () => {
    // What the person picked is saved as it is. An untouched field keeps a
    // stored task's model (the placeholder included); on a new task it saves
    // the placeholder for the harness's own list, so each run resolves the
    // harness's configuration then (see `modelToSend`), and likewise for an
    // agent that picks its own model.
    const untouched = !modelPicked && !model.trim();
    const current = {
      ...draft,
      model:
        !modelPicked && stored?.trim()
          ? stored
          : untouched && agentPicksModel
            ? HARNESS_DEFAULT_MODEL
            : modelToSend(model, modelPicked, isNativeList(catalog)),
      // Empty clears a level the task had; leaving it out would keep it.
      ...(canSetEffort ? { reasoning_effort: effort ?? "" } : {}),
      ...(canFilter ? { webhook_filters: savedFilters(draft.webhook_filters ?? []) } : {}),
    };
    const found = validateDraft(current);
    // Choosing a harness that is not installed is refused; a stored task left
    // on its own harness may still be saved (its run reports the missing CLI).
    const harnessChanged =
      !task || base.harness !== current.harness || base.agent_id !== current.agent_id;
    if (!harnessInstalled && harnessChanged) {
      found.harness = t("schedules.validate.harnessNotInstalled");
    }
    setErrors(found);
    if (Object.keys(found).length > 0) return;
    const sent = changes.current;
    const told = conflict;
    let clash: typeof conflict = null;
    setConflict(null);
    setSaveError(null);
    setKept(false);
    setForm((latest) => ({ ...latest, sending: draft }));
    const saved = task
      ? await schedules.saveSchedule(task.task_id, (now) => {
          if (!now) return current;
          const merged = draftToSave(form, current, draftOf(now), told);
          if (merged.conflicts.length === 0) return merged.draft;
          clash = { parts: merged.conflicts, now: draftOf(now) };
          return null;
        })
      : await schedules.createSchedule(current);
    if (!saved) {
      // What was put back meanwhile is as it was before: it follows the task again.
      const at = schedules.getSchedulesState().tasks.find((each) => each.task_id === task?.task_id);
      setForm((latest) => {
        const free = { ...latest, sending: null };
        return at ? followTask(free, draftOf(at)) : free;
      });
      setConflict(clash);
      if (!clash) setSaveError(schedules.getSchedulesState().saveError);
      return;
    }
    const done = changes.current === sent;
    // What was written meanwhile stays, now as a change to what was saved.
    setForm((latest) => ({ ...followTask(latest, draftOf(saved), draft), sending: null }));
    setKept(!done);
    onSaved(saved, done);
  };

  return (
    <section
      className="q-group"
      aria-label={task ? t("schedules.editor.editLabel") : t("schedules.editor.newLabel")}
    >
      <div className="q-group-head">
        <h2>{task ? t("schedules.editor.editTitle") : t("schedules.newTask")}</h2>
        <button type="button" className="q-btn ghost" onClick={onClose}>
          {t("common:close")}
        </button>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("textGeneration.name")}</div>
          <FieldError message={errors.name} />
        </div>
        <div className="ctl">
          <input
            className="q-input"
            aria-label={t("schedules.editor.nameLabel")}
            aria-invalid={Boolean(errors.name)}
            value={draft.name}
            onChange={(event) => patch({ name: event.target.value })}
            style={{ width: 280 }}
          />
        </div>
      </div>

      <ScheduleFields
        draft={draft}
        error={errors.schedule}
        onChange={(schedule) => patch({ schedule })}
      />

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("schedules.editor.timezone")}</div>
          <div className="s">{t("schedules.editor.timezoneHint")}</div>
          <FieldError message={errors.timezone} />
        </div>
        <div className="ctl">
          <SuggestInput
            aria-label={t("schedules.editor.timezone")}
            value={draft.timezone}
            onValueChange={(next) => patch({ timezone: next })}
            suggestions={timezoneOptions(timezone)}
            showLabel={t("common:showSuggestions")}
            mono
            className="w-80 phone:w-full"
          />
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("schedules.editor.destination")}</div>
          <div className="s">{destinationHint(draft.destination)}</div>
        </div>
        <div className="ctl">
          <ChipSelect<ScheduleDraft["destination"]>
            label={t("schedules.editor.destination")}
            value={draft.destination}
            className="w-55"
            options={DESTINATIONS.map((value) => ({
              value,
              label: describeDestination(value),
            }))}
            onChange={(destination) => patch({ destination })}
          />
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("schedules.editor.workspace")}</div>
          <FieldError message={errors.workspace} />
        </div>
        <div className="ctl">
          <SuggestInput
            aria-label={t("schedules.editor.workspaceLabel")}
            value={draft.workspace_path}
            onValueChange={(next) => patch({ workspace_path: next })}
            suggestions={projects.map((project) => project.path)}
            showLabel={t("common:showSuggestions")}
            mono
            className="w-80 phone:w-full"
          />
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("schedules.editor.harness")}</div>
          <FieldError message={errors.harness} />
        </div>
        <div className="ctl">
          <ChipSelect<string>
            label={t("schedules.editor.harness")}
            value={draft.harness === "acp" ? `acp:${draft.agent_id ?? ""}` : draft.harness}
            className="w-50"
            options={[
              ...harnesses.map((kind) => ({ value: kind, label: harnessLabel(kind) })),
              // The task's own harness stays visible when it is not installed,
              // but it cannot be picked again.
              ...(draft.harness !== "acp" && !harnesses.includes(draft.harness)
                ? [
                    {
                      value: draft.harness,
                      label: t("harnesses.acp.notInstalledOption", {
                        name: harnessLabel(draft.harness),
                      }),
                      disabled: true,
                    },
                  ]
                : []),
              ...agents.map((agent) => ({
                value: `acp:${agent.id}`,
                label: agent.installed
                  ? `${HARNESS_LABELS.acp} · ${agent.name}`
                  : t("harnesses.acp.notInstalledOption", {
                      name: `${HARNESS_LABELS.acp} · ${agent.name}`,
                    }),
                ...(agent.installed ? {} : { disabled: true }),
              })),
              ...(draft.harness === "acp" &&
              draft.agent_id &&
              !agents.some((agent) => agent.id === draft.agent_id)
                ? [
                    {
                      value: `acp:${draft.agent_id}`,
                      label: `${HARNESS_LABELS.acp} · ${draft.agent_id}`,
                      disabled: true,
                    },
                  ]
                : []),
            ]}
            onChange={(value) => {
              // The fast tier was the last harness's.
              const noFast = draft.fast ? { fast: false } : {};
              if (value.startsWith("acp:")) {
                const agent = value.slice(4) || (agents[0]?.id ?? null);
                // The model starts over on the agent's own default (see
                // `useModelChoice` above).
                patch({ harness: "acp", agent_id: agent, model: base.model, ...noFast });
                return;
              }
              patch({
                harness: value as HarnessKind,
                agent_id: null,
                model: base.model,
                ...noFast,
              });
            }}
          />
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("sourceControl.model")}</div>
          <FieldError message={errors.model} />
        </div>
        <div className="ctl">
          <ModelField
            harness={draft.harness}
            agentId={agentId}
            name={
              draft.harness === "acp"
                ? (agents.find((agent) => agent.id === agentId)?.name ?? agentId ?? "")
                : harnessLabel(draft.harness)
            }
            value={model}
            onChange={(next) => {
              pickModel(next);
              patch({ model: next });
            }}
            ariaLabel={t("sourceControl.model")}
            {...(agentPicksModel ? { placeholder: t("dialogs:newThread.agent.agentPicks") } : {})}
            className="w-80 phone:w-full"
            remote={remoteList}
          />
        </div>
      </div>

      {canSetEffort && efforts.length > 0 ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("schedules.editor.effort")}</div>
            {effort === null ? <div className="s">{t("schedules.editor.effortHint")}</div> : null}
          </div>
          <div className="ctl">
            <ChipSelect<string>
              label={t("schedules.editor.effort")}
              value={effort === null ? EFFORT_UNSET : `level:${effort}`}
              className="w-47.5"
              options={[
                { value: EFFORT_UNSET, label: t("schedules.editor.effortUnset") },
                ...efforts.map((level) => ({
                  value: `level:${level}`,
                  label: effortLabel(level),
                })),
              ]}
              onChange={(value) =>
                patch({
                  reasoning_effort: value === EFFORT_UNSET ? null : value.slice("level:".length),
                })
              }
            />
          </div>
        </div>
      ) : null}

      {canSetEffort && fastOffered ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("common:fast")}</div>
            <div className="s">{t("dialogs:newThread.fastHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={draft.fast === true}
              aria-label={t("common:fast")}
              onCheckedChange={() => patch({ fast: draft.fast !== true })}
            />
          </div>
        </div>
      ) : null}

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.permissions")}</div>
        </div>
        <div className="ctl">
          <ChipSelect<ScheduleDraft["runtime_mode"]>
            label={t("threads.permissions")}
            value={draft.runtime_mode}
            className="w-47.5"
            options={MODE_CHOICES.map((choice) => ({
              value: choice.value,
              label: t(`common:permissionModes.${choice.value}`),
            }))}
            onChange={(runtime_mode) => patch({ runtime_mode })}
          />
        </div>
      </div>

      <div className="q-field q-field-block">
        <div className="lab">
          <div className="t">{t("schedules.editor.prompt")}</div>
          <FieldError message={errors.prompt} />
        </div>
        <div className="ctl" style={{ flexDirection: "column", alignItems: "stretch" }}>
          <textarea
            className="q-input"
            aria-label={t("schedules.editor.prompt")}
            rows={6}
            value={draft.prompt}
            onChange={(event) => patch({ prompt: event.target.value })}
          />
        </div>
      </div>

      {canFilter ? (
        <WebhookFilters
          filters={draft.webhook_filters ?? []}
          error={errors.filters}
          onChange={(webhook_filters) => patch({ webhook_filters })}
        />
      ) : null}
      {draft.schedule.kind === "webhook" ? <WebhookPanel task={task} /> : null}

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("schedules.editor.enabled")}</div>
          <div className="s">{t("schedules.editor.enabledHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={draft.enabled}
            aria-label={t("schedules.editor.enabledLabel")}
            onCheckedChange={() => patch({ enabled: !draft.enabled })}
          />
        </div>
      </div>

      <div className="q-savebar">
        {saveError ? (
          <span className="note err" role="alert">
            {saveError}
          </span>
        ) : conflict ? (
          <span className="note" role="alert">
            {t("schedules.editor.conflict", { parts: describeParts(conflict.parts) })}
          </span>
        ) : Object.keys(errors).length > 0 ? (
          <span className="note" role="alert">
            {t("schedules.editor.fixFields")}
          </span>
        ) : offline ? (
          <span className="note" role="status">
            {t("scope.notReached")}
          </span>
        ) : kept ? (
          <span className="note" role="status">
            {t("schedules.editor.savedBefore")}
          </span>
        ) : null}
        <button type="button" className="q-btn ghost" onClick={onClose}>
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={saving || on?.online === false}
          onClick={() => void save()}
        >
          <SwapLabel labels={[t("schedules.editor.save"), t("common:saving")]} on={saving} />
        </button>
      </div>
    </section>
  );
}

function timezoneOptions(preferred: string): string[] {
  try {
    return Intl.supportedValuesOf("timeZone");
  } catch {
    return [preferred];
  }
}

/** One run in the history list. */
function RunRow({ run }: { run: ScheduleRun }) {
  const { t } = useTranslation(["settings", "common"]);
  const on = useContext(ScheduleComputerContext);
  const at = new Date(run.started_at);
  // A run's thread is on the schedule's own computer: one behind the computer
  // in front is opened by its scoped id, never looked for on the front.
  const threadId = run.thread_id
    ? on && !on.front
      ? scopedThreadId(on.key, run.thread_id)
      : run.thread_id
    : null;
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{outcomeWord(run)}</div>
        <div className="s">
          {Number.isNaN(at.getTime()) ? "" : formatDateTime(at)}
          {run.scheduled_for
            ? ` · ${t("schedules.run.scheduled", { when: formatDateTime(new Date(run.scheduled_for)) })}`
            : ""}
          {run.detail ? ` · ${scheduleNotice(run.detail)}` : ""}
        </div>
      </div>
      <div className="ctl">
        {run.thread_id ? (
          <button
            type="button"
            className="q-btn ghost"
            onClick={() => threadId && openThread(threadId)}
          >
            {t("schedules.run.openThread")}
          </button>
        ) : null}
      </div>
    </div>
  );
}

/** One task in the list. */
function TaskRow({
  task,
  onEdit,
  onHistory,
  onDelete,
}: {
  task: ScheduleTask;
  onEdit: () => void;
  onHistory: () => void;
  onDelete: () => void;
}) {
  const schedules = useSchedulesStore();
  const { t } = useTranslation(["settings", "common"]);
  const busy = schedules.useSchedules((state) => state.saving);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const filtered = filteredText(task);
  const toggle = async () => {
    setError(null);
    const ok = await schedules.setScheduleEnabled(task.task_id, !task.enabled);
    if (!ok) setError(schedules.getSchedulesState().saveError ?? t("schedules.task.toggleFailed"));
  };
  const run = async () => {
    setRunning(true);
    setError(null);
    const ok = await schedules.runScheduleNow(task.task_id);
    if (!ok) {
      const message = schedules.getSchedulesState().saveError;
      setError(message ? scheduleNotice(message) : t("schedules.task.runFailed"));
    }
    setRunning(false);
  };
  return (
    <div className="q-field q-field-auto">
      <div className="lab">
        <div className="t">{task.name}</div>
        <div className="s">
          {describeSchedule(task.schedule)} · {describeDestination(task.destination)} ·{" "}
          {task.timezone}
        </div>
        <div className="s">
          {nextRunText(task)}
          {` · ${describeRun(task.last_run)}`}
        </div>
        {filtered ? <div className="s">{filtered}</div> : null}
        {error ? (
          <div className="s" role="alert" style={{ color: "var(--danger)" }}>
            {error}
          </div>
        ) : null}
      </div>
      <div className="ctl q-task-acts">
        {task.schedule.kind !== "webhook" ? (
          <button
            type="button"
            className="q-btn secondary"
            disabled={running || busy}
            aria-label={t("schedules.task.runLabel", { name: task.name })}
            onClick={() => void run()}
          >
            <SwapLabel
              labels={[t("schedules.task.run"), t("forges.device.starting")]}
              on={running}
            />
          </button>
        ) : null}
        {/* The rest folds into a menu, as an access key's row does, so every
            row ends in the same two places: the menu, then the switch. */}
        <Menu>
          <MenuTrigger
            className="q-ibtn"
            aria-label={t("proxy.keys.actions", { label: task.name })}
          >
            <MoreHorizontalIcon className="q-icon" aria-hidden />
          </MenuTrigger>
          <MenuContent align="end" className="w-44">
            <MenuItem
              icon={<PencilIcon />}
              aria-label={t("harnesses.acp.editLabel", { name: task.name })}
              onSelect={onEdit}
            >
              {t("common:edit")}
            </MenuItem>
            <MenuItem
              icon={<HistoryIcon />}
              aria-label={t("schedules.task.historyLabel", { name: task.name })}
              onSelect={onHistory}
            >
              {t("schedules.task.history")}
            </MenuItem>
            <MenuSeparator />
            <MenuItem
              icon={<Trash2Icon />}
              destructive
              aria-label={t("schedules.task.deleteLabel", { name: task.name })}
              onSelect={onDelete}
            >
              {t("common:delete")}
            </MenuItem>
          </MenuContent>
        </Menu>
        <Switch
          checked={task.enabled}
          aria-label={
            task.enabled
              ? t("schedules.task.pause", { name: task.name })
              : t("schedules.task.resume", { name: task.name })
          }
          disabled={busy}
          onCheckedChange={() => void toggle()}
        />
      </div>
    </div>
  );
}

/**
 * Settings → Scheduled tasks (ADR-159): each computer runs its own tasks, so
 * each connected computer has its own section, read and changed through its
 * own client.
 */
export function SchedulesSettings() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-form">
      <h1>{t("schedules.title")}</h1>
      <p className="lead">{t("schedules.lead")}</p>
      <EachComputer>{(part) => <ComputerSchedules part={part} />}</EachComputer>
    </div>
  );
}

function ComputerSchedules({ part }: { part: SettingsComputer }) {
  const store = storeForComputer("schedules", part.computer.key, (client) =>
    createSchedulesStore(client as () => ReinClient),
  );
  const harnesses = useHarnessStoreOf(part.computer.key);
  return (
    <SchedulesStoreContext.Provider value={store}>
      <ScheduleComputerContext.Provider
        value={{
          key: part.computer.key,
          front: part.computer.front,
          online: part.computer.online,
          waiting: part.computer.waiting === true,
          harnesses,
        }}
      >
        <ComputerTasks
          computer={part.computer.key}
          online={part.computer.online}
          waiting={part.computer.waiting === true}
        />
      </ScheduleComputerContext.Provider>
    </SchedulesStoreContext.Provider>
  );
}

/** One computer's tasks, their editor and their runs. */
function ComputerTasks({
  computer,
  online,
  waiting,
}: {
  computer: MachineKey;
  online: boolean;
  /** Not reached now, but not given up on yet: still loading (ADR-297). */
  waiting: boolean;
}) {
  const schedules = useSchedulesStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useApp((state) => sliceFor(computer, state)?.localHostId ?? null);
  const daemonTimezone = useApp((state) => sliceFor(computer, state)?.daemonTimezone ?? null);
  const timezone = daemonTimezone || localTimezone();
  const tasks = schedules.useSchedules((state) => state.tasks);
  const loaded = schedules.useSchedules((state) => state.loaded);
  const loading = schedules.useSchedules((state) => state.loading);
  const error = schedules.useSchedules((state) => state.error);
  const saveError = schedules.useSchedules((state) => state.saveError);
  const runsLoading = schedules.useSchedules((state) => state.runsLoading);
  const runsError = schedules.useSchedules((state) => state.runsError);
  const runs = schedules.useSchedules((state) => state.runs);

  // Each opening is its own session, so a late save closes only the form it was
  // sent from. Edit on the task that is open leaves what is written in it.
  const [editing, setEditing] = useState<{ session: number; task: ScheduleTask | null } | null>(
    null,
  );
  const sessions = useRef(0);
  const edit = (task: ScheduleTask | null) => {
    if (editing && editing.task?.task_id === task?.task_id) return;
    sessions.current += 1;
    setEditing({ session: sessions.current, task });
  };
  const [historyFor, setHistoryFor] = useState<ScheduleTaskId | null>(null);
  const [removing, setRemoving] = useState<ScheduleTask | null>(null);

  // Again after a reconnect: a change made meanwhile sent this page nothing.
  useEffect(() => {
    if (online) void schedules.loadSchedules();
  }, [schedules, online]);
  // Every computer's task frames arrive; each list takes its own computer's.
  useEffect(
    () =>
      onScheduleFrame((event, source) => {
        if (frameMachine(source, getState().focus ?? "") === computer) {
          schedules.applyScheduleEvent(event);
        }
      }),
    [schedules, computer],
  );

  const historyTask = historyFor
    ? (tasks.find((task) => task.task_id === historyFor) ?? null)
    : null;
  const openHistory = (taskId: ScheduleTaskId) => {
    setHistoryFor(taskId);
    void schedules.loadScheduleRuns(taskId);
  };

  return (
    <>
      {saveError ? (
        <p role="alert" style={{ color: "var(--danger)" }}>
          {saveError}
        </p>
      ) : null}

      {editing ? (
        <ScheduleEditor
          key={editing.session}
          task={editing.task}
          host={host ?? ""}
          timezone={timezone}
          onClose={() => setEditing(null)}
          onSaved={(saved, done) =>
            setEditing((open) =>
              open?.session !== editing.session ? open : done ? null : { ...open, task: saved },
            )
          }
        />
      ) : null}

      <div className="q-group">
        <div className="q-group-head">
          <h2>{t("schedules.tasks")}</h2>
          <div className="q-harness-head">
            <RefreshButton disabled={loading || !online} onRefresh={schedules.loadSchedules} />
            <button
              type="button"
              className="q-btn secondary"
              disabled={!host}
              onClick={() => edit(null)}
            >
              <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("schedules.newTask")}
            </button>
          </div>
        </div>
        {/* What failed stands where the list would, under a heading that stays. */}
        {error ? (
          <p className="q-muted" role="alert">
            {error.message}
          </p>
        ) : null}
        {!loaded && (online || waiting) ? (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={3} />
          </LoadingState>
        ) : !loaded ? (
          <p className="q-muted">{t("worktrees.offline")}</p>
        ) : tasks.length === 0 ? (
          error ? null : (
            <p className="q-muted">{t("schedules.empty")}</p>
          )
        ) : (
          tasks.map((task) => (
            <TaskRow
              key={task.task_id}
              task={task}
              onEdit={() => edit(task)}
              onHistory={() => openHistory(task.task_id)}
              onDelete={() => setRemoving(task)}
            />
          ))
        )}
      </div>

      {historyTask ? (
        <div className="q-group">
          <div className="q-group-head">
            <h2>{t("schedules.historyTitle", { name: historyTask.name })}</h2>
            <button type="button" className="q-btn ghost" onClick={() => setHistoryFor(null)}>
              {t("common:close")}
            </button>
          </div>
          {runsError ? (
            <p role="alert" style={{ color: "var(--danger)" }}>
              {runsError}
            </p>
          ) : null}
          {runsLoading === historyTask.task_id ? (
            <LoadingState label={t("common:loading")}>
              <SkeletonFields rows={2} control="none" />
            </LoadingState>
          ) : (runs[historyTask.task_id]?.length ?? 0) === 0 ? (
            <p className="q-muted">{t("schedules.noRuns")}</p>
          ) : (
            runs[historyTask.task_id]?.map((run) => <RunRow key={run.run_id} run={run} />)
          )}
        </div>
      ) : null}

      <ConfirmDialog
        open={removing !== null}
        title={t("schedules.delete.title")}
        description={removing ? t("schedules.delete.description", { name: removing.name }) : ""}
        confirmLabel={t("common:delete")}
        onOpenChange={(open) => {
          if (!open) setRemoving(null);
        }}
        onConfirm={() => {
          if (removing) void schedules.deleteSchedule(removing.task_id);
          setRemoving(null);
        }}
      />
    </>
  );
}
