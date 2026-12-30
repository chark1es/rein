/**
 * The Scheduled tasks editor's pure rules.
 *
 * The daemon is the authority on saving (it validates again and computes the
 * next real run). These helpers keep the form quiet and immediate: a field
 * error appears before a request is sent, and the list describes each task in
 * the same words the editor uses.
 */
import type {
  IntervalUnit,
  ScheduleDestination,
  ScheduleDraft,
  ScheduleRun,
  ScheduleSpec,
  ScheduleTask,
  WebhookFilter,
  WebhookFilterOp,
} from "@/gen";
import { activeLocale, i18n } from "@/lib/i18n";
import { sameJson } from "@/lib/store/threadList";

export type ScheduleKind = ScheduleSpec["kind"];
export type ScheduleField =
  | "name"
  | "workspace"
  | "harness"
  | "model"
  | "prompt"
  | "timezone"
  | "schedule"
  | "filters";
export type ScheduleFormErrors = Partial<Record<ScheduleField, string>>;
type CronField = "minute" | "hour" | "dayOfMonth" | "month" | "dayOfWeek";

/** The schedule kinds in the order the editor offers them. */
export const SCHEDULE_KINDS: ScheduleKind[] = [
  "once",
  "every",
  "daily",
  "weekly",
  "cron",
  "webhook",
];

/** A schedule kind in the editor's words. */
export function scheduleKindLabel(kind: ScheduleKind): string {
  return i18n.t(`settings:schedules.kinds.${kind}`);
}

/** Where a run goes, in the order the editor offers them. */
export const DESTINATIONS: ScheduleDestination[] = [
  "new_thread",
  "continue_thread",
  "fresh_session",
];

/** What a destination means, under the picker. */
export function destinationHint(destination: ScheduleDestination): string {
  return i18n.t(`settings:schedules.destinations.${destination}.hint`);
}

/** Weekdays as the editor numbers them (Monday = 1). */
export const WEEKDAYS: number[] = [1, 2, 3, 4, 5, 6, 7];

/**
 * A weekday's name in the active language, from Intl rather than a list of
 * words. 2024-01-01 was a Monday, so day `n` is 2024-01-0n.
 */
export function weekdayName(day: number, width: "short" | "long"): string {
  const date = new Date(Date.UTC(2024, 0, day, 12));
  return new Intl.DateTimeFormat(activeLocale(), { weekday: width, timeZone: "UTC" }).format(date);
}

/** The webhook placeholders, with one example each. */
export const WEBHOOK_PLACEHOLDERS = [
  { token: "{{body.path}}", id: "jsonField", example: "{{body.pull_request.html_url}}" },
  { token: "{{headers.name}}", id: "header", example: "{{headers.x-github-event}}" },
  { token: "{{query.name}}", id: "query", example: "{{query.ref}}" },
  { token: "{{body}}", id: "body", example: null },
  { token: "{{request}}", id: "request", example: null },
] as const;

/** What a webhook placeholder stands for. The example is never interpolated. */
export function placeholderHint(entry: (typeof WEBHOOK_PLACEHOLDERS)[number]): string {
  return entry.example
    ? i18n.t(`settings:schedules.placeholders.${entry.id}`, { example: entry.example })
    : i18n.t(`settings:schedules.placeholders.${entry.id}`);
}

/** The most filters the daemon keeps on one task (`MAX_WEBHOOK_FILTERS`). */
export const MAX_WEBHOOK_FILTERS = 16;

/** The tests a filter can make, in the order the editor offers them. */
export const WEBHOOK_FILTER_OPS: WebhookFilterOp[] = ["equals", "not_equals", "contains", "exists"];

/** A filter's test in the editor's words. */
export function filterOpLabel(op: WebhookFilterOp): string {
  return i18n.t(`settings:schedules.filters.ops.${op}`);
}

/** The filters as they are saved: a path may be typed like its placeholder, in braces. */
export function savedFilters(filters: readonly WebhookFilter[]): WebhookFilter[] {
  return filters.map(({ path, op, value }) => ({
    path: path
      .trim()
      .replace(/^\{\{(.*)\}\}$/, "$1")
      .trim(),
    op,
    value: op === "exists" ? "" : value,
  }));
}

/** Why the filters cannot be saved, naming the first row at fault. */
export function filterProblem(filters: readonly WebhookFilter[]): string | null {
  const t = i18n.getFixedT(null, "settings", "schedules.validate");
  for (const [index, { path, op, value }] of filters.entries()) {
    const row = index + 1;
    if (!/^(body|headers|query)\../.test(path)) return t("filterPath", { row });
    if (op !== "exists" && !value.trim()) return t("filterValue", { row });
  }
  return null;
}

/** What the filters of a webhook task have ignored, for the list. */
export function filteredText(task: ScheduleTask): string | null {
  const seen = task.webhook_filtered;
  if (!seen) return null;
  return i18n.t("settings:schedules.filters.ignored", {
    count: seen.count,
    when: formatDateTime(new Date(seen.last_at)),
    path: seen.path,
  });
}

/** A blank draft for a new task. */
export function emptyDraft(host: string, timezone: string): ScheduleDraft {
  return {
    name: "",
    host,
    workspace_path: "",
    harness: "claude_code",
    agent_id: null,
    model: "",
    runtime_mode: "approval_required",
    prompt: "",
    schedule: { kind: "daily", time: "09:00" },
    timezone,
    destination: "new_thread",
    enabled: true,
  };
}

/** The editable draft of a stored task. */
export function draftOf(task: ScheduleTask): ScheduleDraft {
  return {
    name: task.name,
    host: task.host,
    workspace_path: task.workspace_path,
    harness: task.harness,
    agent_id: task.agent_id,
    model: task.model,
    // A daemon from before these leaves them out, and so does its draft.
    ...(task.reasoning_effort === undefined ? {} : { reasoning_effort: task.reasoning_effort }),
    ...(task.fast === undefined ? {} : { fast: task.fast }),
    runtime_mode: task.runtime_mode,
    prompt: task.prompt,
    schedule: task.schedule,
    ...(task.webhook_filters === undefined ? {} : { webhook_filters: task.webhook_filters }),
    timezone: task.timezone,
    destination: task.destination,
    enabled: task.enabled,
  };
}

/**
 * What of a task is taken or kept as one: fields that only mean something
 * together, such as a schedule with its time zone and filters, or a harness
 * with its model.
 */
const DRAFT_PARTS = {
  name: ["name"],
  schedule: ["schedule", "timezone", "webhook_filters"],
  destination: ["destination"],
  workspace: ["host", "workspace_path"],
  agent: ["harness", "agent_id", "model", "reasoning_effort", "fast"],
  permissions: ["runtime_mode"],
  prompt: ["prompt"],
  enabled: ["enabled"],
} as const satisfies Record<string, readonly (keyof ScheduleDraft)[]>;

export type DraftPart = keyof typeof DRAFT_PARTS;
const PARTS = Object.keys(DRAFT_PARTS) as DraftPart[];

/** Whether two drafts agree on `part`. Unset, null and empty are one answer. */
function samePart(a: ScheduleDraft, b: ScheduleDraft, part: DraftPart): boolean {
  return DRAFT_PARTS[part].every((field) => sameJson(a[field] || null, b[field] || null));
}

/** `into` with the `part` of `from`; a field `from` leaves out is left out. */
function withPart(into: ScheduleDraft, from: ScheduleDraft, part: DraftPart): ScheduleDraft {
  const next: Record<string, unknown> = { ...into };
  for (const field of DRAFT_PARTS[part]) {
    if (from[field] === undefined) delete next[field];
    else next[field] = from[field];
  }
  return next as ScheduleDraft;
}

/** An open editor: what it shows, and the saved task its changes were made to. */
export type ScheduleForm = {
  base: ScheduleDraft;
  draft: ScheduleDraft;
  /** How often the saved task's harness and model were taken over. */
  agentTaken: number;
  /** What it showed when the save on its way was sent; null while none is. */
  sending: ScheduleDraft | null;
};

export function formFor(draft: ScheduleDraft): ScheduleForm {
  return { base: draft, draft, agentTaken: 0, sending: null };
}

/**
 * The form after the saved task changed: what the person left alone follows it,
 * what they changed stays theirs. `sent` is what this form saved, when the
 * change is its own: what was not written since is then left alone too. While that
 * save is on its way the task may change first, and a field put back to how it was
 * before the save is one the person changed over that save, though it looks untouched.
 */
export function followTask(
  form: ScheduleForm,
  saved: ScheduleDraft,
  sent: ScheduleDraft | null = null,
): ScheduleForm {
  let next = form;
  const { sending } = form;
  for (const part of PARTS) {
    const putBack =
      sending !== null &&
      samePart(form.draft, form.base, part) &&
      !samePart(form.draft, sending, part);
    if (samePart(form.draft, saved, part)) {
      if (!samePart(form.base, saved, part)) {
        next = { ...next, base: withPart(next.base, saved, part) };
      }
    } else if (samePart(form.draft, sent ?? form.base, part) && (sent || !putBack)) {
      next = {
        ...next,
        base: withPart(next.base, saved, part),
        draft: withPart(next.draft, saved, part),
        agentTaken: next.agentTaken + (part === "agent" ? 1 : 0),
      };
    } else if (sent || (putBack && samePart(saved, sending, part))) {
      // Written after the save was sent, over what the save made of it. What somebody
      // else wrote there meanwhile is not that, and is followed once the save has ended.
      next = { ...next, base: withPart(next.base, saved, part) };
    }
  }
  return next;
}

/**
 * What a save sends. Only what the person changed comes from the form (as
 * `filled`, the form with what its pickers stand for); the rest is the task as
 * it is now, so a save never undoes a pause made somewhere else. `conflicts`
 * names all that both changed, unless `told` named each of them already, as it is now.
 */
export function draftToSave(
  form: ScheduleForm,
  filled: ScheduleDraft,
  now: ScheduleDraft,
  told: { parts: readonly DraftPart[]; now: ScheduleDraft } | null,
): { draft: ScheduleDraft; conflicts: DraftPart[] } {
  let draft = now;
  const conflicts: DraftPart[] = [];
  for (const part of PARTS) {
    if (samePart(form.draft, form.base, part)) continue;
    draft = withPart(draft, filled, part);
    if (!samePart(form.base, now, part) && !samePart(filled, now, part)) conflicts.push(part);
  }
  const wasTold = (part: DraftPart) =>
    told?.parts.includes(part) === true && samePart(told.now, now, part);
  return { draft, conflicts: conflicts.every(wasTold) ? [] : conflicts };
}

/** The changed parts in the editor's words, as one list. */
export function describeParts(parts: readonly DraftPart[]): string {
  const t = i18n.getFixedT(null, "settings");
  const words: Record<DraftPart, string> = {
    name: t("textGeneration.name"),
    schedule: t("schedules.editor.schedule"),
    destination: t("schedules.editor.destination"),
    workspace: t("schedules.editor.workspace"),
    agent: t("schedules.editor.harness"),
    permissions: t("threads.permissions"),
    prompt: t("schedules.editor.prompt"),
    enabled: t("schedules.editor.enabled"),
  };
  return new Intl.ListFormat(activeLocale(), { type: "conjunction" }).format(
    parts.map((part) => words[part]),
  );
}

/**
 * Switches the schedule kind, keeping the fields that still make sense.
 *
 * A time carries from daily/weekly/once. A webhook prompt keeps its text and
 * the new webhook path is created by the daemon on save.
 */
export function withKind(draft: ScheduleDraft, kind: ScheduleKind): ScheduleDraft {
  if (draft.schedule.kind === kind) return draft;
  const time =
    draft.schedule.kind === "once" ||
    draft.schedule.kind === "daily" ||
    draft.schedule.kind === "weekly"
      ? draft.schedule.time
      : "09:00";
  const schedule: ScheduleSpec =
    kind === "once"
      ? { kind: "once", date: today(), time }
      : kind === "every"
        ? { kind: "every", count: 1, unit: "hours" }
        : kind === "daily"
          ? { kind: "daily", time }
          : kind === "weekly"
            ? { kind: "weekly", days: [1, 2, 3, 4, 5], time }
            : kind === "cron"
              ? { kind: "cron", expression: "0 9 * * *" }
              : { kind: "webhook" };
  return { ...draft, schedule };
}

/** Today's local date, for a new once schedule. */
export function today(now = new Date()): string {
  const year = now.getFullYear();
  const month = String(now.getMonth() + 1).padStart(2, "0");
  const day = String(now.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

/**
 * Whether the daemon behind `tasks` lets a task name its effort and fast tier.
 * One from before that would drop them without a word, and its tasks come
 * without the field. With no task to go by, it is taken for a current one.
 */
export function effortKnown(tasks: readonly ScheduleTask[]): boolean {
  return tasks.every((task) => task.reasoning_effort !== undefined);
}

/** The browser's IANA zone, or UTC when it cannot name one. */
export function localTimezone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

/** Whether a string names an IANA zone the browser knows. */
export function knownTimezone(name: string): boolean {
  if (!name.trim()) return false;
  try {
    new Intl.DateTimeFormat(undefined, { timeZone: name.trim() });
    return true;
  } catch {
    return false;
  }
}

const TIME = /^([01]\d|2[0-3]):[0-5]\d$/;
const DATE = /^\d{4}-\d{2}-\d{2}$/;

/** Whether a `YYYY-MM-DD` string is a real calendar date. */
export function realDate(value: string): boolean {
  if (!DATE.test(value)) return false;
  const parsed = new Date(`${value}T00:00:00.000Z`);
  return !Number.isNaN(parsed.getTime()) && parsed.toISOString().slice(0, 10) === value;
}

/** Client-side validation; the daemon validates again before saving. */
export function validateDraft(draft: ScheduleDraft): ScheduleFormErrors {
  const errors: ScheduleFormErrors = {};
  const t = i18n.getFixedT(null, "settings", "schedules.validate");
  if (!draft.name.trim()) errors.name = t("nameRequired");
  else if (draft.name.trim().length > 120) errors.name = t("nameTooLong");
  if (!draft.workspace_path.trim()) errors.workspace = t("workspaceRequired");
  else if (!isAbsolute(draft.workspace_path)) {
    errors.workspace = t("workspaceAbsolute");
  }
  if (!draft.model.trim()) errors.model = t("modelRequired");
  if (!draft.prompt.trim()) errors.prompt = t("promptRequired");
  if (!knownTimezone(draft.timezone)) errors.timezone = t("timezone");

  const schedule = draft.schedule;
  if (schedule.kind === "once") {
    if (!realDate(schedule.date) || !TIME.test(schedule.time)) {
      errors.schedule = t("dateTime");
    }
  } else if (schedule.kind === "every") {
    if (!Number.isInteger(schedule.count) || schedule.count < 1 || schedule.count > 10_080) {
      errors.schedule = t("intervalRange");
    }
  } else if (schedule.kind === "daily") {
    if (!TIME.test(schedule.time)) errors.schedule = t("time");
  } else if (schedule.kind === "weekly") {
    if (schedule.days.length === 0) errors.schedule = t("weekday");
    else if (!TIME.test(schedule.time)) errors.schedule = t("time");
  } else if (schedule.kind === "cron") {
    const problem = cronProblem(schedule.expression);
    if (problem) errors.schedule = problem;
  } else if (schedule.kind === "webhook") {
    const problem = filterProblem(draft.webhook_filters ?? []);
    if (problem) errors.filters = problem;
  }
  return errors;
}

/** Whether a path is absolute on any supported platform. */
export function isAbsolute(path: string): boolean {
  const value = path.trim();
  return value.startsWith("/") || /^[A-Za-z]:[\\/]/.test(value) || value.startsWith("\\\\");
}

/**
 * A field-level check for the five-field cron form.
 *
 * The daemon owns the real parser (ranges, steps, day-of-month/day-of-week
 * either semantics and a next-run search). This only catches the obvious
 * mistakes early so a save is not sent for them.
 */
export function cronProblem(expression: string): string | null {
  const t = i18n.getFixedT(null, "settings", "schedules.cron");
  const fields = expression.trim().split(/\s+/).filter(Boolean);
  if (fields.length !== 5) {
    return t("fiveFields");
  }
  const bounds: Array<[CronField, number, number]> = [
    ["minute", 0, 59],
    ["hour", 0, 23],
    ["dayOfMonth", 1, 31],
    ["month", 1, 12],
    ["dayOfWeek", 0, 7],
  ];
  for (let index = 0; index < fields.length; index += 1) {
    const [fieldName, minimum, maximum] = bounds[index] as [CronField, number, number];
    const name = t(`fields.${fieldName}`);
    const field = fields[index] ?? "";
    for (const part of field.split(",")) {
      const [range = "", step] = part.split("/");
      if (part.includes("/") && (!step || !/^\d+$/.test(step) || Number(step) === 0)) {
        return t("step", { name, part });
      }
      if (range === "*") continue;
      const boundsPart = range?.split("-") ?? [];
      if (boundsPart.length > 2) return t("invalid", { name, part });
      for (const number of boundsPart) {
        if (!/^\d+$/.test(number)) return t("notNumeric", { name, part });
        const value = Number(number);
        if (value < minimum || value > maximum) {
          return t("range", { name, value, minimum, maximum });
        }
      }
      if (boundsPart.length === 2 && Number(boundsPart[0]) > Number(boundsPart[1])) {
        return t("backwards", { name, part });
      }
    }
  }
  return null;
}

/** One sentence for the list. */
export function describeSchedule(spec: ScheduleSpec): string {
  const t = i18n.getFixedT(null, "settings", "schedules.describe");
  switch (spec.kind) {
    case "once":
      return t("once", { date: spec.date, time: spec.time });
    case "every":
      return spec.unit === "minutes"
        ? t("everyMinutes", { count: spec.count })
        : t("everyHours", { count: spec.count });
    case "daily":
      return t("daily", { time: spec.time });
    case "weekly": {
      const names = spec.days
        .filter((day) => WEEKDAYS.includes(day))
        .map((day) => weekdayName(day, "short"));
      const days = new Intl.ListFormat(activeLocale(), {
        style: "narrow",
        type: "conjunction",
      }).format(names);
      return t("weekly", { days, time: spec.time });
    }
    case "cron":
      return t("cron", { expression: spec.expression });
    case "webhook":
      return t("webhook");
  }
}

/** The destination in the list's words. */
export function describeDestination(destination: ScheduleDestination): string {
  return DESTINATIONS.includes(destination)
    ? i18n.t(`settings:schedules.destinations.${destination}.label`)
    : destination;
}

/** A local, readable next-run line, or what the task is waiting for. */
export function nextRunText(task: ScheduleTask, now = new Date()): string {
  const t = i18n.getFixedT(null, "settings", "schedules.next");
  if (task.schedule.kind === "webhook") return t("webhook");
  if (!task.enabled) return t("paused");
  if (!task.next_run_at) return t("none");
  const at = new Date(task.next_run_at);
  if (Number.isNaN(at.getTime())) return "";
  const when = formatDateTime(at);
  return at.getTime() <= now.getTime() ? t("due", { when }) : t("next", { when });
}

/** A short local date and time. */
export function formatDateTime(at: Date): string {
  try {
    return new Intl.DateTimeFormat(activeLocale(), {
      dateStyle: "medium",
      timeStyle: "short",
    }).format(at);
  } catch {
    return at.toISOString();
  }
}

/** The daemon sends these notices as English text, including to older clients.
 * Translate only exact matches and preserve other diagnostics verbatim. */
export function scheduleNotice(detail: string): string {
  const source = i18n.getFixedT("en", "settings", "schedules.run");
  const t = i18n.getFixedT(null, "settings", "schedules.run");
  for (const key of [
    "heldReceipt",
    "heldThread",
    "heldInterrupted",
    "heldRepair",
    "heldWebhook",
    "heldRun",
    "unsavedLaunch",
  ] as const) {
    if (detail === source(key)) return t(key);
  }
  return detail;
}

/** The outcome of the last run in the list, with its detail. */
export function describeRun(run: ScheduleRun | null): string {
  const t = i18n.getFixedT(null, "settings", "schedules.run");
  if (!run) return t("never");
  const at = new Date(run.started_at);
  const when = Number.isNaN(at.getTime()) ? "" : formatDateTime(at);
  const detail = run.detail ? ` · ${scheduleNotice(run.detail)}` : "";
  switch (run.outcome) {
    case "started":
      return t("ran", { when });
    case "skipped":
      return `${t("skipped", { when })}${detail}`;
    case "failed":
      return `${t("failed", { when })}${detail}`;
  }
}

/** The outcome in one word, for the history table. */
export function outcomeWord(run: ScheduleRun): string {
  return i18n.t(`settings:schedules.outcome.${run.outcome}`);
}

/** The interval unit in the editor's words. */
export function unitLabel(unit: IntervalUnit): string {
  return i18n.t(`settings:schedules.units.${unit}`);
}

/** Whether the task's prompt can use webhook placeholders. */
export function isWebhook(spec: ScheduleSpec): boolean {
  return spec.kind === "webhook";
}
