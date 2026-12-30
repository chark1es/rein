import "@/styles/pages.css";
import "@/styles/viewParts.css";
import "./workflows.css";

import {
  ChevronLeftIcon,
  ChevronRightIcon,
  CircleAlertIcon,
  CircleCheckIcon,
  CircleDashedIcon,
  CircleDotIcon,
  CircleIcon,
  CircleMinusIcon,
  CircleSlashIcon,
  CircleXIcon,
  ClockIcon,
  CopyIcon,
  CornerLeftUpIcon,
  ExternalLinkIcon,
  PlayIcon,
  RadioIcon,
  RotateCwIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { type FormEvent, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { PhoneBackButton, PhoneLargeTitle, PhoneSettingsBack } from "@/components/shell/PhoneNav";
import { Markdown } from "@/components/thread/Markdown";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { describeSchedule } from "@/features/schedules/scheduleForm";
import type {
  ProtoError,
  WorkflowAsk,
  WorkflowDefinition,
  WorkflowRunStatus,
  WorkflowRunSummary,
  WorkflowSignalField,
  WorkflowSignalWait,
  WorkflowStepRun,
  WorkflowStepStatus,
} from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { aboveIn, usePress } from "@/hooks/use-press";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatDateTime, i18n } from "@/lib/i18n";
import { formatDuration, formatRelativeTime } from "@/lib/i18n/durations";
import { goUp } from "@/lib/platform/goBack";
import { navigate, openThread, useApp } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";
import {
  cancelRun,
  loadRun,
  parseRunFilter,
  type RunFilter,
  retryRun,
  runFilterText,
  sendSignal,
  setRunFilter,
  startRun,
  useWorkflowsPage,
  useWorkflowsPageFeed,
  watchRun,
  webhookPath,
} from "./pageStore";
import { answerAsk, setWorkflowsEnabled, useWorkflows } from "./store";

/** The page's address, and a run's under it. */
export const WORKFLOWS_PATH = "/library/workflows";
const runPath = (runId: string) => `${WORKFLOWS_PATH}/runs/${encodeURIComponent(runId)}`;

function go(path: string): void {
  navigate({ kind: "placeholder", surface: "library", path });
}

/** Back to the overview from a run. */
function closeRun(): void {
  goUp({ kind: "placeholder", surface: "library", path: WORKFLOWS_PATH });
}

/** The run a path names, or null for the overview. */
export function runIdFromPath(path: string | undefined): string | null {
  const match = /^\/library\/workflows\/runs\/([^/]+)\/?$/.exec(path ?? "");
  return match?.[1] ? decodeURIComponent(match[1]) : null;
}

/**
 * Settings → Tools → Workflows (ADR-152).
 *
 * The overview lists questions waiting for the person, the definition files
 * (with their errors) and recent runs, which a tag or a subject narrows; a
 * run opens in place with its steps. The definitions are files on the
 * computer: the page starts, answers, signals, cancels and retries runs, and
 * never edits a step.
 */
export function WorkflowsPage({ path }: { path?: string }) {
  const { t } = useTranslation("workflows");
  const isPhone = useIsPhone();
  const supported = useWorkflows((state) => state.supported);
  const settings = useWorkflows((state) => state.settings);
  const settingsError = useWorkflows((state) => state.settingsError);
  const on = supported === true && settings?.settings.enabled === true;
  useWorkflowsPageFeed(on);
  const runId = runIdFromPath(path);
  const runTitle = useWorkflowsPage((state) =>
    runId ? (state.details[runId]?.summary.title ?? null) : null,
  );

  const title = t("title");
  let body: React.ReactNode;
  if (supported === false) {
    body = <PageNotice title={t("unsupported.title")} body={t("unsupported.body")} />;
  } else if (!settings) {
    body = settingsError ? (
      <PageNotice title={t("error.title")} body={errorWords(settingsError).message} />
    ) : (
      <LoadingState label={t("loading")}>
        <SkeletonFields rows={4} />
      </LoadingState>
    );
  } else if (!settings.settings.enabled) {
    body = <OffNotice editable={settings.editable} dir={settings.dir} />;
  } else if (runId) {
    body = <RunDetail runId={runId} canRun={settings.can_run} />;
  } else {
    body = <Overview dir={settings.dir} canRun={settings.can_run} editable={settings.editable} />;
  }

  return (
    <main className="q-main" aria-label={title}>
      {isPhone ? (
        <PhoneLargeTitle
          title={runId ? (runTitle ?? t("run.title")) : title}
          back={
            runId ? <PhoneBackButton label={title} onClick={closeRun} /> : <PhoneSettingsBack />
          }
        />
      ) : null}
      <div className="q-page">
        <div className="q-form wide q-wf">{body}</div>
      </div>
    </main>
  );
}

function PageNotice({ title, body }: { title: string; body: string }) {
  return (
    <div className="q-wf-notice">
      <h2>{title}</h2>
      <p>{body}</p>
    </div>
  );
}

function OffNotice({ editable, dir }: { editable: boolean; dir: string }) {
  const { t } = useTranslation("workflows");
  const saving = useWorkflows((state) => state.saving);
  const [error, setError] = useState<ProtoError | null>(null);
  return (
    <div className="q-wf-notice">
      <h2>{t("off.title")}</h2>
      <p>{t("off.body")}</p>
      <p className="q-wf-dir">
        <span>{t("off.folder")}</span> <code className="q-mono">{dir}</code>
      </p>
      {editable ? (
        <button
          type="button"
          className="q-btn secondary"
          disabled={saving}
          onClick={() => void setWorkflowsEnabled(true).then(setError)}
        >
          {t("off.turnOn")}
        </button>
      ) : (
        <p className="q-muted">{t("off.askAdmin")}</p>
      )}
      {error ? (
        <p className="q-wf-error" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
    </div>
  );
}

function Overview({ dir, canRun, editable }: { dir: string; canRun: boolean; editable: boolean }) {
  const { t } = useTranslation("workflows");
  const isPhone = useIsPhone();
  const asks = useWorkflows((state) => state.asks);
  const definitions = useWorkflowsPage((state) => state.definitions);
  const definitionsError = useWorkflowsPage((state) => state.definitionsError);
  const runs = useWorkflowsPage((state) => state.runs);
  const runsError = useWorkflowsPage((state) => state.runsError);
  const runFilter = useWorkflowsPage((state) => state.runFilter);
  const filtered = runFilter.tags.length > 0 || runFilter.subject !== null;

  return (
    <>
      {isPhone ? null : (
        <div className="q-form-head">
          <div>
            <h1>{t("title")}</h1>
            <p className="lead">
              {t("lead")} <code className="q-mono q-wf-path">{dir}</code>
            </p>
          </div>
        </div>
      )}
      {isPhone ? (
        <p className="q-wf-lead">
          {t("lead")} <code className="q-mono q-wf-path">{dir}</code>
        </p>
      ) : null}

      {asks.length > 0 ? (
        <section className="q-group" aria-labelledby="wf-asks">
          <div className="q-group-head">
            <h2 id="wf-asks">{t("asks.title")}</h2>
          </div>
          <div className="q-wf-asks">
            {asks.map((ask) => (
              <AskCard
                key={askKey(ask)}
                ask={ask}
                canRun={canRun}
                showRun
                above={aboveIn(asks.map(askKey))(askKey(ask))}
              />
            ))}
          </div>
        </section>
      ) : null}

      <section className="q-group" aria-labelledby="wf-defs">
        <div className="q-group-head">
          <h2 id="wf-defs">{t("definitions.title")}</h2>
        </div>
        {definitionsError ? (
          <p className="q-wf-error" role="alert">
            {errorWords(definitionsError).message}
          </p>
        ) : definitions === null ? (
          <LoadingState label={t("loading")}>
            <SkeletonFields rows={2} />
          </LoadingState>
        ) : definitions.length === 0 ? (
          <div className="q-wf-empty">
            <p>{t("definitions.empty")}</p>
            <p className="q-muted">{t("definitions.emptyHint")}</p>
          </div>
        ) : (
          <ul className="q-wf-list">
            {definitions.map((definition) => (
              <DefinitionRow
                key={definition.file}
                definition={definition}
                canRun={canRun}
                editable={editable}
              />
            ))}
          </ul>
        )}
      </section>

      <section className="q-group" aria-labelledby="wf-runs">
        <div className="q-group-head">
          <h2 id="wf-runs">{t("runs.title")}</h2>
        </div>
        {filtered || (runs && runs.length > 0) ? (
          <RunFilterField key={runFilterText(runFilter)} filter={runFilter} />
        ) : null}
        {runsError ? (
          <p className="q-wf-error" role="alert">
            {errorWords(runsError).message}
          </p>
        ) : runs === null ? (
          <LoadingState label={t("loading")}>
            <SkeletonFields rows={3} />
          </LoadingState>
        ) : runs.length === 0 ? (
          <p className="q-muted q-wf-none">{filtered ? t("runs.noMatch") : t("runs.empty")}</p>
        ) : (
          <ul className="q-wf-list">
            {runs.map((run) => (
              <RunRow key={run.run_id} run={run} />
            ))}
          </ul>
        )}
      </section>
    </>
  );
}

/** Narrows the runs to a subject and `#tags`, on Enter. */
function RunFilterField({ filter }: { filter: RunFilter }) {
  const { t } = useTranslation("workflows");
  const [text, setText] = useState(() => runFilterText(filter));
  return (
    <form
      className="q-wf-filter"
      onSubmit={(event) => {
        event.preventDefault();
        setRunFilter(parseRunFilter(text));
      }}
    >
      <SearchIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
      <input
        className="q-input"
        value={text}
        aria-label={t("filter.label")}
        placeholder={t("filter.placeholder")}
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        enterKeyHint="search"
        onChange={(event) => setText(event.target.value)}
      />
      {filter.tags.length > 0 || filter.subject ? (
        <button
          type="button"
          className="q-btn ghost"
          onClick={() => setRunFilter(parseRunFilter(""))}
        >
          <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("filter.clear")}
        </button>
      ) : null}
    </form>
  );
}

function DefinitionRow({
  definition,
  canRun,
  editable,
}: {
  definition: WorkflowDefinition;
  canRun: boolean;
  editable: boolean;
}) {
  const { t } = useTranslation("workflows");
  const [open, setOpen] = useState(false);
  const [showHook, setShowHook] = useState(false);
  const starting = useWorkflowsPage((state) => Boolean(state.pending[`start:${definition.name}`]));
  const [error, setError] = useState<ProtoError | null>(null);

  const start = async (payload: Record<string, string>) => {
    setError(null);
    try {
      const runId = await startRun(definition.name, payload);
      setOpen(false);
      // Null: the computer changed while the run started; it is not this one's.
      if (runId) go(runPath(runId));
    } catch (failure) {
      setError(toProtoError(failure));
    }
  };

  if (definition.error) {
    return (
      <li className="q-wf-def">
        <div className="q-wf-def-main">
          <div className="q-wf-def-text">
            <div className="q-wf-def-title">
              <span>{definition.name}</span>
              <span className="q-wf-state danger">
                <CircleXIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("definitions.cannotRun")}
              </span>
            </div>
            <div className="q-wf-meta">
              <code className="q-mono q-wf-file">{definition.file}</code>
            </div>
            <p className="q-wf-def-error">{definition.error}</p>
          </div>
        </div>
      </li>
    );
  }

  const meta: string[] = [t("definitions.steps", { count: definition.steps.length })];
  // The schedule in the reader's language; a daemon that predates
  // `schedule_spec` only sends its English description.
  if (definition.schedule_spec) {
    const described = describeSchedule(definition.schedule_spec);
    meta.push(
      definition.schedule_timezone
        ? t("definitions.scheduleIn", { schedule: described, zone: definition.schedule_timezone })
        : described,
    );
  } else if (definition.schedule) {
    meta.push(definition.schedule);
  }
  if (definition.webhook) meta.push(t("definitions.webhook"));
  if (definition.concurrency > 1) {
    meta.push(t("definitions.concurrency", { count: definition.concurrency }));
  }
  const busy =
    definition.active_runs + definition.queued_runs > 0
      ? definition.queued_runs > 0
        ? t("definitions.activeQueued", {
            active: definition.active_runs,
            queued: definition.queued_runs,
          })
        : t("definitions.active", { count: definition.active_runs })
      : null;

  return (
    <li className="q-wf-def">
      <div className="q-wf-def-main">
        <div className="q-wf-def-text">
          <div className="q-wf-def-title">
            <span>{definition.title}</span>
            <span className="q-wf-version">
              {t("definitions.version", { version: definition.version })}
            </span>
          </div>
          {definition.description ? (
            <p className="q-wf-def-desc">{definition.description}</p>
          ) : null}
          <div className="q-wf-meta">
            <code className="q-mono q-wf-file">{definition.file}</code>
            {meta.map((item) => (
              <span key={item}>{item}</span>
            ))}
            {busy ? <span>{busy}</span> : null}
          </div>
        </div>
        <div className="q-wf-def-actions">
          {definition.webhook && editable ? (
            <button
              type="button"
              className="q-btn ghost"
              aria-expanded={showHook}
              onClick={() => setShowHook((value) => !value)}
            >
              {t("webhook.show")}
            </button>
          ) : null}
          {canRun ? (
            <button
              type="button"
              className="q-btn secondary"
              disabled={starting}
              aria-expanded={definition.payload.length > 0 ? open : undefined}
              onClick={() => {
                if (definition.payload.length === 0) void start({});
                else setOpen((value) => !value);
              }}
            >
              <PlayIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("definitions.run")}
            </button>
          ) : null}
        </div>
      </div>
      {showHook ? <WebhookPanel workflow={definition.name} /> : null}
      {open ? (
        <StartForm
          definition={definition}
          busy={starting}
          onCancel={() => setOpen(false)}
          onStart={(payload) => void start(payload)}
        />
      ) : null}
      {error ? (
        <p className="q-wf-error" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
    </li>
  );
}

function StartForm({
  definition,
  busy,
  onCancel,
  onStart,
}: {
  definition: WorkflowDefinition;
  busy: boolean;
  onCancel: () => void;
  onStart: (payload: Record<string, string>) => void;
}) {
  const { t } = useTranslation("workflows");
  const [values, setValues] = useState<Record<string, string>>(() =>
    Object.fromEntries(definition.payload.map((field) => [field.name, field.default ?? ""])),
  );
  const missing = definition.payload.some(
    (field) => field.required && !(values[field.name] ?? "").trim(),
  );
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (missing || busy) return;
    onStart(values);
  };
  return (
    <form
      className="q-wf-start"
      onSubmit={submit}
      aria-label={t("start.label", { workflow: definition.title })}
    >
      {definition.payload.map((field) => {
        const id = `wf-${definition.name}-${field.name}`;
        return (
          <label key={field.name} className="q-wf-field" htmlFor={id}>
            <span className="t">
              {field.label}
              {field.required ? null : <span className="q-muted"> {t("start.optional")}</span>}
            </span>
            {field.multiline ? (
              <textarea
                id={id}
                className="q-input"
                rows={3}
                value={values[field.name] ?? ""}
                onChange={(event) => setValues({ ...values, [field.name]: event.target.value })}
              />
            ) : (
              <input
                id={id}
                className="q-input"
                value={values[field.name] ?? ""}
                onChange={(event) => setValues({ ...values, [field.name]: event.target.value })}
              />
            )}
          </label>
        );
      })}
      <p className="q-wf-note">{t("start.note")}</p>
      <div className="q-wf-start-actions">
        <button type="button" className="q-btn ghost" onClick={onCancel}>
          {t("start.cancel")}
        </button>
        <button type="submit" className="q-btn secondary" disabled={missing || busy}>
          <PlayIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("start.submit")}
        </button>
      </div>
    </form>
  );
}

function WebhookPanel({ workflow }: { workflow: string }) {
  const { t } = useTranslation("workflows");
  const [path, setPath] = useState<string | null>(null);
  const [error, setError] = useState<ProtoError | null>(null);
  const [loading, setLoading] = useState(false);
  const read = (rotate: boolean) => {
    setLoading(true);
    webhookPath(workflow, rotate)
      .then((value) => {
        setPath(value);
        setError(null);
      })
      .catch((failure) => setError(toProtoError(failure)))
      .finally(() => setLoading(false));
  };
  // Read when the panel opens; the list never carries the secret.
  // biome-ignore lint/correctness/useExhaustiveDependencies: once per workflow
  useEffect(() => read(false), [workflow]);
  const copy = async () => {
    if (!path) return;
    try {
      await navigator.clipboard.writeText(path);
      pushToast({ title: i18n.t("workflows:webhook.copied"), variant: "success" });
    } catch {
      pushToast({ title: i18n.t("workflows:webhook.copyFailed"), variant: "error" });
    }
  };
  return (
    <div className="q-wf-hook">
      <p className="q-wf-note">{t("webhook.hint")}</p>
      <div className="q-wf-hook-row">
        <code className="q-mono q-wf-hook-path">{path ?? (loading ? "…" : "—")}</code>
        <button type="button" className="q-btn ghost" disabled={!path} onClick={() => void copy()}>
          <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("webhook.copy")}
        </button>
        <button type="button" className="q-btn ghost" disabled={loading} onClick={() => read(true)}>
          <RotateCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("webhook.rotate")}
        </button>
      </div>
      {error ? (
        <p className="q-wf-error" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
    </div>
  );
}

const RUN_GLYPH: Record<WorkflowRunStatus, typeof CircleIcon> = {
  queued: ClockIcon,
  running: CircleDotIcon,
  waiting: CircleIcon,
  succeeded: CircleCheckIcon,
  stopped: CircleSlashIcon,
  failed: CircleXIcon,
  cancelled: CircleMinusIcon,
};

/** The status as a glyph and a word, never colour alone. */
function RunState({ run }: { run: WorkflowRunSummary }) {
  const { t } = useTranslation("workflows");
  const { status } = run;
  // A signal comes from elsewhere, so the run needs nothing from the person.
  if (status === "waiting" && run.signal) {
    return (
      <span className="q-wf-state busy">
        <RadioIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("signal.state")}
      </span>
    );
  }
  const Glyph = RUN_GLYPH[status];
  return (
    <span
      className={cn(
        "q-wf-state",
        status === "waiting" && "you",
        status === "failed" && "danger",
        status === "running" && "busy",
      )}
    >
      {status === "waiting" ? (
        <span className="q-dot you" aria-hidden />
      ) : (
        <Glyph className="q-icon s14" strokeWidth={1.5} aria-hidden />
      )}
      {t(`status.${status}`)}
    </span>
  );
}

/** What the computer says about a run cancelled with nothing left to report. */
const PLAIN_CANCEL = "Cancelled.";

function RunRow({ run }: { run: WorkflowRunSummary }) {
  const { t } = useTranslation("workflows");
  const now = useNow();
  const meta = [t(`trigger.${run.trigger}`), formatRelativeTime(run.created_at, now)];
  const line =
    run.status === "waiting" && run.ask
      ? run.ask.title
      : run.status === "waiting" && run.signal
        ? t("signal.waits", { name: run.signal.name })
        : run.status === "running" && run.current_step
          ? t("runs.atStep", { step: run.current_step })
          : run.detail;
  return (
    <li>
      <button type="button" className="q-wf-run" onClick={() => go(runPath(run.run_id))}>
        <span className="q-wf-run-text">
          <span className="q-wf-run-title">
            <span className="nm">{run.title}</span>
            <RunState run={run} />
          </span>
          <span className="q-wf-meta">
            {run.subject ? <span className="q-wf-subject">{run.subject}</span> : null}
            {run.tags?.map((tag) => (
              <span key={`#${tag}`}>#{tag}</span>
            ))}
            {meta.map((item) => (
              <span key={item}>{item}</span>
            ))}
            {line ? <span className="q-wf-run-line">{line}</span> : null}
          </span>
        </span>
        <ChevronRightIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
      </button>
    </li>
  );
}

const askKey = (ask: WorkflowAsk) => `${ask.run_id}:${ask.step_id}`;

/**
 * A question from a run. It is one of the few bordered objects on the page,
 * like an agent's approval: it names the workflow, asks, and offers the
 * file's answers, the first of them as the primary action.
 */
function AskCard({
  ask,
  canRun,
  showRun,
  above = "",
}: {
  ask: WorkflowAsk;
  canRun: boolean;
  showRun?: boolean;
  /** What stands above it in a list of them. */
  above?: string;
}) {
  const { t } = useTranslation("workflows");
  const now = useNow();
  const online = useApp((state) => state.connection.status === "online");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<ProtoError | null>(null);
  const press = usePress({ asks: above });
  const answer = (choice: string) => {
    setBusy(choice);
    setError(null);
    void answerAsk(ask, choice).then((failure) => {
      setBusy(null);
      setError(failure);
      if (!failure) void loadRun(ask.run_id);
    });
  };
  return (
    <section className="q-wf-ask" aria-label={t("asks.label", { workflow: ask.workflow_title })}>
      <div className="q-wf-ask-head">
        <span className="q-dot you" aria-hidden />
        <span className="who">{t("asks.from", { workflow: ask.workflow_title })}</span>
        <span className="when">{formatRelativeTime(ask.asked_at, now)}</span>
      </div>
      <p className="q-wf-ask-title">{ask.title}</p>
      {ask.body ? (
        // The body is often an agent's reply: rendered like a message, with
        // raw HTML left out and unsafe links dropped (react-markdown's
        // defaults), never as literal `##` and `**`.
        <Markdown text={ask.body} className="q-wf-ask-body" />
      ) : null}
      <div className="q-wf-ask-actions">
        {showRun ? (
          <button
            type="button"
            className="q-btn ghost q-wf-ask-open"
            onClick={() => go(runPath(ask.run_id))}
          >
            {t("asks.openRun")}
          </button>
        ) : null}
        <span className="grow" />
        {ask.choices.map((choice, index) => (
          <button
            key={choice}
            type="button"
            className={cn("q-btn", index === 0 ? "primary" : "secondary")}
            disabled={!canRun || !online || busy !== null}
            // The next step's question can have the same answers (ADR-322).
            {...press.button(
              JSON.stringify([ask.run_id, ask.step_id, ask.asked_at, ask.title, ask.body, choice]),
              { onClick: () => answer(choice) },
            )}
          >
            {choice}
          </button>
        ))}
      </div>
      {!canRun ? <p className="q-wf-note">{t("asks.viewOnly")}</p> : null}
      {canRun && !online ? <p className="q-wf-note">{t("asks.offline")}</p> : null}
      {error ? (
        <p className="q-wf-error" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
    </section>
  );
}

/** One signal field's text as the value its type takes; undefined when it does not fit. */
function signalValue(field: WorkflowSignalField, text: string): unknown {
  const trimmed = text.trim();
  switch (field.kind) {
    case "string":
      return text;
    case "boolean":
      return trimmed === "true" ? true : trimmed === "false" ? false : undefined;
    case "number":
    case "integer": {
      const value = trimmed === "" ? Number.NaN : Number(trimmed);
      const fits = field.kind === "integer" ? Number.isSafeInteger(value) : Number.isFinite(value);
      return fits ? value : undefined;
    }
    case "json":
      try {
        return JSON.parse(trimmed);
      } catch {
        return undefined;
      }
  }
}

/**
 * The signal a run waits for. It usually comes from a script or an agent, so
 * the card names what to send and keeps sending it by hand one step away.
 */
function SignalCard({
  runId,
  signal,
  canRun,
}: {
  runId: string;
  signal: WorkflowSignalWait;
  canRun: boolean;
}) {
  const { t } = useTranslation("workflows");
  const now = useNow();
  const online = useApp((state) => state.connection.status === "online");
  const [open, setOpen] = useState(false);
  const [values, setValues] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);

  const payload: Record<string, unknown> = {};
  let ready = true;
  for (const field of signal.fields) {
    const text = values[field.name] ?? "";
    if (text.trim() === "") {
      if (field.required) ready = false;
      continue;
    }
    const value = signalValue(field, text);
    if (value === undefined) ready = false;
    else payload[field.name] = value;
  }
  const change = (name: string, text: string) => setValues({ ...values, [name]: text });
  const send = (event: FormEvent) => {
    event.preventDefault();
    if (!ready || busy || !online) return;
    setBusy(true);
    setError(null);
    void sendSignal(runId, signal.name, payload).then((failure) => {
      setBusy(false);
      setError(failure);
    });
  };

  return (
    <section className="q-wf-signal" aria-label={t("signal.label", { name: signal.name })}>
      <div className="q-wf-signal-head">
        <RadioIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
        <span className="t">{t("signal.waits", { name: signal.name })}</span>
        {signal.expires_at ? (
          <span className="when">
            {t("signal.expires", { when: formatRelativeTime(signal.expires_at, now) })}
          </span>
        ) : null}
        {canRun ? (
          <button
            type="button"
            className="q-btn ghost"
            aria-expanded={open}
            onClick={() => setOpen((value) => !value)}
          >
            {t("signal.byHand")}
          </button>
        ) : null}
      </div>
      {open && canRun ? (
        <form className="q-wf-start" onSubmit={send} aria-label={t("signal.send")}>
          {signal.fields.map((field) => {
            const id = `wf-signal-${runId}-${field.name}`;
            const text = values[field.name] ?? "";
            const name = (
              <span className="t" id={`${id}-name`}>
                {field.name}
                {field.required ? null : <span className="q-muted"> {t("start.optional")}</span>}
              </span>
            );
            if (field.kind === "boolean") {
              return (
                <div key={field.name} className="q-wf-field">
                  {name}
                  <SegmentedControl
                    aria-labelledby={`${id}-name`}
                    value={text}
                    onValueChange={(value) => change(field.name, String(value))}
                  >
                    <SegmentedControlItem value="true">{t("signal.yes")}</SegmentedControlItem>
                    <SegmentedControlItem value="false">{t("signal.no")}</SegmentedControlItem>
                  </SegmentedControl>
                </div>
              );
            }
            const invalid = text.trim() !== "" && signalValue(field, text) === undefined;
            return (
              <label key={field.name} className="q-wf-field" htmlFor={id}>
                {name}
                {field.kind === "json" ? (
                  <textarea
                    id={id}
                    className="q-input q-mono"
                    rows={3}
                    value={text}
                    aria-invalid={invalid}
                    onChange={(event) => change(field.name, event.target.value)}
                  />
                ) : (
                  <input
                    id={id}
                    className="q-input"
                    inputMode={field.kind === "string" ? "text" : "decimal"}
                    value={text}
                    aria-invalid={invalid}
                    onChange={(event) => change(field.name, event.target.value)}
                  />
                )}
                {invalid ? (
                  <span className="q-wf-error">
                    {field.kind === "json"
                      ? t("signal.badJson")
                      : field.kind === "integer"
                        ? t("signal.badInteger")
                        : t("signal.badNumber")}
                  </span>
                ) : null}
              </label>
            );
          })}
          <div className="q-wf-start-actions">
            <button type="submit" className="q-btn secondary" disabled={!ready || busy || !online}>
              {t("signal.send")}
            </button>
          </div>
        </form>
      ) : null}
      {error ? (
        <p className="q-wf-error" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
    </section>
  );
}

const STEP_GLYPH: Record<WorkflowStepStatus, typeof CircleIcon> = {
  pending: CircleIcon,
  running: CircleDotIcon,
  waiting: CircleIcon,
  succeeded: CircleCheckIcon,
  skipped: CircleDashedIcon,
  failed: CircleXIcon,
  interrupted: CircleAlertIcon,
  cancelled: CircleMinusIcon,
};

function RunDetail({ runId, canRun }: { runId: string; canRun: boolean }) {
  const { t } = useTranslation("workflows");
  const isPhone = useIsPhone();
  const now = useNow();
  const run = useWorkflowsPage((state) => state.details[runId] ?? null);
  const error = useWorkflowsPage((state) => state.detailErrors[runId] ?? null);
  const cancelling = useWorkflowsPage((state) => Boolean(state.pending[`cancel:${runId}`]));
  const retrying = useWorkflowsPage((state) => Boolean(state.pending[`retry:${runId}`]));
  const asks = useWorkflows((state) => state.asks);
  const [actionError, setActionError] = useState<ProtoError | null>(null);
  useEffect(() => watchRun(runId), [runId]);

  const back = isPhone ? null : (
    <button type="button" className="q-wf-crumb" onClick={closeRun}>
      <ChevronLeftIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      {t("title")}
    </button>
  );
  if (error && !run) {
    return (
      <>
        {back}
        <PageNotice title={t("run.missing")} body={errorWords(error).message} />
      </>
    );
  }
  if (!run) {
    return (
      <>
        {back}
        <LoadingState label={t("loading")}>
          <SkeletonFields rows={4} />
        </LoadingState>
      </>
    );
  }
  const summary = run.summary;
  const active =
    summary.status === "queued" || summary.status === "running" || summary.status === "waiting";
  const ask =
    asks.find((entry) => entry.run_id === summary.run_id) ??
    (summary.status === "waiting" ? summary.ask : null);
  const parent = summary.parent ?? null;
  const show = (filter: RunFilter) => {
    setRunFilter(filter);
    go(WORKFLOWS_PATH);
  };
  const act = (action: (id: string) => Promise<ProtoError | null>) => {
    setActionError(null);
    void action(summary.run_id).then(setActionError);
  };

  return (
    <>
      {back}
      <div className="q-wf-run-head">
        <div className="q-wf-run-head-text">
          {/* On a phone the nav bar's title already names the run. */}
          {isPhone ? null : <h1>{summary.title}</h1>}
          <div className="q-wf-meta">
            <RunState run={summary} />
            <span>{t(`trigger.${summary.trigger}`)}</span>
            <span>{t("definitions.version", { version: summary.version })}</span>
            <span>{t("run.started", { when: formatRelativeTime(summary.created_at, now) })}</span>
            <code className="q-mono q-wf-file">{summary.run_id}</code>
          </div>
          {summary.subject || summary.tags?.length || parent ? (
            <div className="q-wf-meta">
              {parent ? (
                <button
                  type="button"
                  className="q-wf-link"
                  onClick={() => go(runPath(parent.run_id))}
                >
                  <CornerLeftUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {t("run.openParent")}
                </button>
              ) : null}
              {summary.subject ? (
                <Tip lazy label={t("filter.showSame")}>
                  <button
                    type="button"
                    className="q-wf-link"
                    onClick={() => show({ tags: [], subject: summary.subject ?? null })}
                  >
                    {summary.subject}
                  </button>
                </Tip>
              ) : null}
              {summary.tags?.map((tag) => (
                <Tip lazy key={tag} label={t("filter.showSame")}>
                  <button
                    type="button"
                    className="q-wf-link"
                    onClick={() => show({ tags: [tag], subject: null })}
                  >
                    #{tag}
                  </button>
                </Tip>
              ))}
            </div>
          ) : null}
        </div>
        {canRun ? (
          <div className="q-wf-run-actions">
            {summary.status === "failed" ? (
              <button
                type="button"
                className="q-btn secondary"
                disabled={retrying}
                onClick={() => act(retryRun)}
              >
                <RotateCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("run.retry")}
              </button>
            ) : null}
            {active ? (
              <button
                type="button"
                className="q-btn ghost danger"
                disabled={cancelling}
                onClick={() => act(cancelRun)}
              >
                {t("run.cancel")}
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
      {summary.detail &&
      (summary.status === "stopped" ||
        // While an agent's turn is still stopping, the computer says why.
        summary.status === "running" ||
        (summary.status === "cancelled" && summary.detail !== PLAIN_CANCEL) ||
        (summary.status === "failed" && !run.steps.some((step) => step.error))) ? (
        <p className={cn("q-wf-detail", summary.status === "failed" && "danger")}>
          {summary.detail}
        </p>
      ) : null}
      {actionError ? (
        <p className="q-wf-error" role="alert">
          {errorWords(actionError).message}
        </p>
      ) : null}
      {ask ? (
        <div className="q-wf-asks">
          <AskCard key={`${ask.run_id}:${ask.step_id}`} ask={ask} canRun={canRun} />
        </div>
      ) : null}
      {summary.status === "waiting" && summary.signal ? (
        <SignalCard
          key={`${summary.run_id}:${summary.signal.step_id}`}
          runId={summary.run_id}
          signal={summary.signal}
          canRun={canRun}
        />
      ) : null}

      <section className="q-group" aria-labelledby="wf-steps">
        <div className="q-group-head">
          <h2 id="wf-steps">{t("run.steps")}</h2>
        </div>
        <ol className="q-wf-steps">
          {run.steps.map((step) => (
            <StepRow key={step.id} step={step} />
          ))}
        </ol>
      </section>

      <details className="q-wf-payload">
        <summary>{t("run.payload")}</summary>
        <pre className="q-mono">{run.payload}</pre>
      </details>
    </>
  );
}

/** The words for a step's state; a wait says what it waits for. */
function useStepState(step: WorkflowStepRun): string {
  const { t } = useTranslation("workflows");
  if (step.status !== "waiting" || step.kind === "ask") return t(`stepStatus.${step.status}`);
  if (step.kind === "signal") return t("wait.signal");
  if (step.kind === "sleep") return t("wait.sleep");
  return t("wait.retry");
}

/** When a step moves on by itself, or null when nothing is set to happen. */
function useStepWake(step: WorkflowStepRun): string | null {
  const { t } = useTranslation("workflows");
  const now = useNow();
  if (!step.wake_at || (step.status !== "waiting" && step.status !== "running")) return null;
  const when = formatRelativeTime(step.wake_at, now);
  if (step.kind === "sleep") return t("wait.wakes", { when });
  if (step.status === "waiting" && step.kind !== "ask" && step.kind !== "signal") {
    return t("wait.nextAttempt", { when });
  }
  return t("wait.timesOut", { when });
}

function StepRow({ step }: { step: WorkflowStepRun }) {
  const { t } = useTranslation("workflows");
  const stepState = useStepState(step);
  const wake = useStepWake(step);
  // Only a question needs the person; every other wait passes without them.
  const needsYou = step.status === "waiting" && step.kind === "ask";
  const Glyph = step.status === "waiting" ? ClockIcon : STEP_GLYPH[step.status];
  const childRun = step.child_run_id ?? null;
  const failed = step.status === "failed" || step.status === "interrupted";
  const [open, setOpen] = useState(failed);
  const took =
    step.started_at && step.finished_at
      ? formatDuration(Date.parse(step.finished_at) - Date.parse(step.started_at))
      : null;
  const hasOutput = Boolean(step.output?.trim()) && step.kind !== "ask" && step.kind !== "stop";
  return (
    <li className={cn("q-wf-step", step.status === "pending" && "pending")}>
      <span className={cn("q-wf-step-glyph", failed && "danger", needsYou && "you")}>
        {needsYou ? (
          <span className="q-dot you" aria-hidden />
        ) : (
          <Glyph className="q-icon s14" strokeWidth={1.5} aria-hidden />
        )}
      </span>
      <div className="q-wf-step-body">
        <div className="q-wf-step-line">
          <span className="nm">{step.id}</span>
          <span className="kind">{t(`kind.${step.kind}`)}</span>
          <span className="grow" />
          <span className={cn("q-wf-step-status", failed && "danger")}>{stepState}</span>
          {took ? <span className="q-wf-step-took">{took}</span> : null}
        </div>
        <div className={cn("q-wf-step-summary", step.kind === "shell" && "q-mono")}>
          {step.summary}
        </div>
        {step.kind === "ask" && step.output ? (
          <div className="q-wf-step-answer">{t("run.answered", { choice: step.output })}</div>
        ) : null}
        {step.exit_code !== null && step.exit_code !== 0 ? (
          <div className="q-wf-step-answer">{t("run.exitCode", { code: step.exit_code })}</div>
        ) : null}
        {step.attempts && step.attempt ? (
          <div className="q-wf-step-answer">
            {t("run.attempt", { attempt: step.attempt, attempts: step.attempts })}
          </div>
        ) : null}
        {wake && step.wake_at ? (
          <div className="q-wf-step-answer">
            <time dateTime={step.wake_at} title={formatDateTime(step.wake_at)}>
              {wake}
            </time>
          </div>
        ) : null}
        {step.error ? (
          <p className={cn("q-wf-step-error", step.status === "skipped" && "quiet")}>
            {step.error}
          </p>
        ) : null}
        <div className="q-wf-step-links">
          {step.thread_id ? (
            <button
              type="button"
              className="q-wf-link"
              onClick={() => openThread(step.thread_id as string)}
            >
              <ExternalLinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("run.openThread")}
            </button>
          ) : null}
          {childRun ? (
            <button type="button" className="q-wf-link" onClick={() => go(runPath(childRun))}>
              <ChevronRightIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("asks.openRun")}
            </button>
          ) : null}
          {hasOutput ? (
            <button
              type="button"
              className="q-wf-link"
              aria-expanded={open}
              onClick={() => setOpen((value) => !value)}
            >
              <SwapLabel labels={[t("run.showOutput"), t("run.hideOutput")]} on={open} />
            </button>
          ) : null}
        </div>
        {hasOutput && open ? <pre className="q-wf-output q-mono">{step.output}</pre> : null}
      </div>
    </li>
  );
}
