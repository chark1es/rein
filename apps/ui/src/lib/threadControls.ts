/**
 * The permission, model and reasoning controls a thread offers.
 *
 * The daemon refuses a value a harness cannot honour, so the picker must not
 * offer one in the first place. These helpers are the client's half of that
 * rule: a harness without a real plan mode, effort control or fast tier shows
 * no row for it.
 */

import type { HarnessKind, HarnessModel, HostId, RuntimeMode, ThreadSummary } from "@/gen";
import { i18n } from "@/lib/i18n";
import { HARNESS_THINKING, isModelPlaceholder } from "@/lib/models";

type ModeEntry = {
  /** rein's permission mode; its label is `common:permissionModes.<value>`. */
  value: RuntimeMode;
  /** The harness's own mode id, when it has one. */
  modeId: string;
};

export type ModeChoice = ModeEntry & {
  /** Label shown in the picker, in the active language. */
  label: string;
};

/** Every permission mode rein knows, with the id harnesses use for it. */
export const MODE_CHOICES: readonly ModeEntry[] = [
  { value: "approval_required", modeId: "default" },
  { value: "auto_accept_edits", modeId: "accept-edits" },
  { value: "plan", modeId: "plan" },
  { value: "full_access", modeId: "auto" },
];

/**
 * The ACP mode ids rein reads as each permission mode.
 *
 * This mirrors the daemon's `runtime_mode_for_id`. An agent names its modes
 * itself (`acceptEdits`, `bypassPermissions`, `read-only`), and the picker must
 * map those onto the same rein mode the daemon does: offering a second table
 * here would offer labels the daemon refuses, or hide modes it accepts.
 */
const MODE_IDS: Record<RuntimeMode, readonly string[]> = {
  approval_required: ["default", "ask", "manual", "supervised"],
  auto_accept_edits: ["accept-edits", "acceptedits", "accept_edits"],
  plan: ["plan", "read-only", "readonly"],
  full_access: ["auto", "full-access", "full_access", "bypass", "bypasspermissions"],
};

/** The rein mode an advertised ACP mode id maps to, when it maps to one. */
export function runtimeModeForModeId(id: string): RuntimeMode | undefined {
  const normalized = id.trim().toLowerCase();
  return (Object.keys(MODE_IDS) as RuntimeMode[]).find((mode) =>
    MODE_IDS[mode].includes(normalized),
  );
}

/** The modes each built-in harness can honour. */
const HARNESS_MODES: Record<HarnessKind, RuntimeMode[]> = {
  claude_code: ["approval_required", "auto_accept_edits", "plan", "full_access"],
  codex: ["approval_required", "auto_accept_edits", "full_access"],
  opencode: ["approval_required", "auto_accept_edits", "full_access"],
  antigravity: ["approval_required", "auto_accept_edits", "plan", "full_access"],
  // A configured agent names its own modes. Until it does, no mode is offered:
  // the dialog and the composer say the agent manages its own mode rather than
  // guessing, because the daemon refuses a mode the agent never advertised.
  acp: ["approval_required", "auto_accept_edits", "plan", "full_access"],
};

/** A permission mode's name in the active language. */
export function modeLabel(mode: RuntimeMode): string {
  const known = MODE_CHOICES.some((choice) => choice.value === mode);
  return i18n.t(`common:permissionModes.${known ? mode : "approval_required"}`);
}

/** The permission modes a thread's harness offers. */
export function threadModeChoices(
  harness: HarnessKind,
  advertisedAgentModes?: readonly string[],
): ModeChoice[] {
  // A newer daemon may advertise a harness this client cannot configure.
  const offered = HARNESS_MODES[harness] ?? [];
  const labelled = (entries: readonly ModeEntry[]): ModeChoice[] =>
    entries.map((entry) => ({ ...entry, label: modeLabel(entry.value) }));
  if (harness !== "acp") {
    return labelled(MODE_CHOICES.filter((choice) => offered.includes(choice.value)));
  }
  // A configured agent's catalogue is authoritative, and an empty or unknown
  // one is not a licence to offer everything: rein cannot map a mode it was not
  // told about, so there is no choice to show until the agent names its modes.
  if (!advertisedAgentModes || advertisedAgentModes.length === 0) return [];
  // Never offer a label the agent did not name, and use the daemon's id mapping
  // so an agent's `acceptEdits`/`bypassPermissions` counts as the mode it names.
  const mapped = new Set(
    advertisedAgentModes
      .map(runtimeModeForModeId)
      .filter((mode): mode is RuntimeMode => mode !== undefined),
  );
  return labelled(
    MODE_CHOICES.filter((choice) => offered.includes(choice.value) && mapped.has(choice.value)),
  );
}

/**
 * The reasoning efforts a thread on `harness` can ask for, or an empty list.
 *
 * `modelEfforts` are the levels the harness CLI reported for the chosen model
 * when it listed its models (Claude Code's `supportedEffortLevels`, Codex's
 * `supportedReasoningEfforts`); `null` when the CLI said the model has no
 * effort control at all.
 *
 * A configured ACP agent is different: its probe describes only the session's
 * default model. `advertised` is its live session's catalogue, passed only once
 * a session reported one, and authoritative even when empty. Before that,
 * `agentEfforts` are the probe's levels, which callers pass only while the
 * chosen model is the agent's default (see {@link isDefaultModelChoice}); a
 * concrete model shows no level until a session reports its catalogue.
 */
export function threadEffortChoices(
  harness: HarnessKind,
  advertised?: readonly string[],
  modelEfforts?: readonly string[] | null,
  agentEfforts?: readonly string[],
): string[] {
  if (harness === "acp") {
    if (advertised) return [...advertised];
    return [...(agentEfforts ?? [])];
  }
  // The CLI said this model has no effort control (see `modelEffortsOf`): no
  // level, and no harness-wide fallback that would send one anyway.
  if (modelEfforts === null) return [];
  // A live session's catalogue is the truth: Codex may narrow the list per
  // model.
  if (advertised && advertised.length > 0) return [...advertised];
  // Before a session, the model's own levels from the detected list.
  if (modelEfforts && modelEfforts.length > 0) return [...modelEfforts];
  // A model the CLI said nothing about keeps the harness's control.
  if (harness === "claude_code" || harness === "codex") {
    return HARNESS_THINKING[harness]?.levels ?? [];
  }
  // OpenCode model variants and Antigravity's model-encoded thinking level are
  // not a thread-level effort control.
  return [];
}

/**
 * The levels a detected model reports for {@link threadEffortChoices}: `null`
 * when its CLI said it has no effort control, `undefined` for a model the list
 * does not name.
 */
export function modelEffortsOf(
  model: HarnessModel | undefined,
): readonly string[] | null | undefined {
  if (!model) return undefined;
  return model.effort_unsupported ? null : model.efforts;
}

/**
 * Whether `model` is the harness's own default: the detected entry marked as
 * the default, or a placeholder (blank, or the `default` alias a thread made
 * by an older client carries).
 */
export function isDefaultModelChoice(model: string, detected: readonly HarnessModel[]): boolean {
  const id = model.trim().toLowerCase();
  if (id === "" || id === "default") return true;
  return detected.some((entry) => entry.is_default && entry.id.toLowerCase() === id);
}

/**
 * The live session's effort catalogue for a thread, or `undefined` while no
 * session has reported one. A non-empty list from an older daemon, which does
 * not say, still counts as reported.
 */
export function reportedEfforts(
  summary: Pick<ThreadSummary, "reasoning_efforts" | "reasoning_efforts_reported">,
): string[] | undefined {
  const efforts = summary.reasoning_efforts ?? [];
  return summary.reasoning_efforts_reported || efforts.length > 0 ? efforts : undefined;
}

/** Whether the harness has a real fast tier. */
export function fastSupported(harness: HarnessKind, agentId?: string | null): boolean {
  // Only Codex publishes a fast service tier. An ACP agent's catalogue is not
  // known here, so it shows no fast row.
  return harness === "codex" && !agentId;
}

/**
 * Whether the Fast row belongs on this thread.
 *
 * The fast tier belongs to the model, so the daemon answers for the thread's
 * current model in `fast_available` from every model a session has described.
 * `true` is the only answer that offers the row: an unknown tier (an older
 * daemon, a model no session has run) or a known "no tier" hides it, because
 * offering Fast on a guess is how a tierless model used to receive one.
 */
export function threadFastSupported(
  summary: Pick<ThreadSummary, "harness" | "fast_available">,
): boolean {
  return summary.fast_available === true;
}

/**
 * Whether a new thread on `model` should offer Fast.
 *
 * The tier belongs to the model, so the answer comes from what threads on the
 * same host already learned about that exact model. Without one the row stays
 * hidden: guessing from the harness is what offered Fast for a model that has
 * no tier.
 */
export function newThreadFastSupported(
  harness: HarnessKind,
  host: HostId | "",
  model: string,
  threads: readonly ThreadSummary[],
): boolean {
  if (!fastSupported(harness)) return false;
  // Each thread on this host keeps the answers its sessions' catalogues
  // reported, per model, so the dialog can answer for a model no thread runs
  // right now.
  for (const thread of threads) {
    if (thread.harness !== harness || thread.host !== host) continue;
    const answer = thread.fast_models?.[model];
    if (typeof answer === "boolean") return answer;
  }
  // Older daemons report only the thread's current model; a thread that ran
  // the chosen model still answers for it.
  const known = threads.find(
    (thread) =>
      thread.harness === harness &&
      thread.host === host &&
      thread.model === model &&
      typeof thread.fast_available === "boolean",
  );
  return known?.fast_available === true;
}

const KNOWN_EFFORTS = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"] as const;
type KnownEffort = (typeof KNOWN_EFFORTS)[number];

/**
 * A human label for one effort value, in the active language. A value rein
 * does not know (an ACP agent names its own) is shown as the agent sent it,
 * capitalised.
 */
export function effortLabel(effort: string): string {
  if ((KNOWN_EFFORTS as readonly string[]).includes(effort)) {
    return i18n.t(`common:efforts.${effort as KnownEffort}`);
  }
  return effort.charAt(0).toUpperCase() + effort.slice(1);
}

/**
 * The choices the model picker offers: the live session's catalogue, the
 * models the harness itself listed before the first session, and proxy models.
 *
 * A live session is the truth: Codex publishes `model/list` at session start
 * and a configured ACP agent names its own models. Before that, the daemon's
 * detected list for the harness stands in. rein never adds a model of its own.
 */
export function threadModelChoices(
  harness: HarnessKind,
  current: string,
  agentModels: readonly string[],
  proxyModels: readonly string[],
  sessionModels: readonly string[] = [],
  detectedModels: readonly string[] = [],
): string[] {
  const known =
    sessionModels.length > 0
      ? [...sessionModels, ...proxyModels]
      : harness === "acp"
        ? [...detectedModels, ...agentModels]
        : [...detectedModels, ...proxyModels];
  // Keep catalogue rows under the pointer and in arrow-key order as the
  // selection changes. Only an unlisted current model needs an extra row.
  if (!known.includes(current)) known.unshift(current);
  return [...new Set(known)].filter((model) => !isModelPlaceholder(model));
}
