import { useState } from "react";

import type { HarnessKind, HarnessModel, HarnessModelCatalog } from "@/gen";
import { HARNESS_DEFAULT_MODEL, isModelPlaceholder } from "@/lib/models";

import { useHarnessModels } from "./modelStore";

/**
 * The model a new-thread form will start with.
 *
 * The form starts on the model the harness itself reports as its default
 * (`is_default`: Codex's configured model, the model Claude Code's own alias
 * resolves to, an ACP session's current model), else the first detected
 * model (a proxy catalogue marks none), and follows the detected list until
 * the person picks or types a model. From then on their choice stands until
 * the host or harness changes. With nothing detected the field stays empty
 * and the form cannot start. rein never hard-codes a model, and no picker
 * offers a "Default" placeholder.
 */
export type ModelChoice = {
  /** The model id the form would start the thread with; "" when none. */
  model: string;
  /** The person chose `model` themselves. */
  picked: boolean;
};

export { isModelPlaceholder };

export const NO_CHOICE: ModelChoice = { model: "", picked: false };

/** A detected list without placeholders: the models a picker offers. */
export function realModels(models: readonly HarnessModel[]): HarnessModel[] {
  return models.filter((model) => !isModelPlaceholder(model.id));
}

/**
 * The harness's own default model, else the first listed model, else
 * nothing. A placeholder is never preferred.
 */
export function preferredModel(models: readonly HarnessModel[]): string {
  const offered = realModels(models);
  return (offered.find((model) => model.is_default) ?? offered[0])?.id ?? "";
}

/**
 * Whether a configured agent is known to name no models (so it picks its
 * own): a fresh probe from this device succeeded and listed none, or, with no
 * such probe, the daemon's stored list was read successfully and is empty. A
 * failed probe or a list in error proves nothing: the picker keeps its search,
 * the error and Refresh instead.
 */
export function agentNamesNoModels(
  catalog: HarnessModelCatalog | undefined,
  probe?: { models: readonly unknown[]; error?: string | null } | null,
): boolean {
  if (probe && !probe.error) return probe.models.length === 0;
  return catalog?.status === "ready" && realModels(catalog.models).length === 0;
}

/**
 * Whether a model list is the harness's own (or a configured agent's), as
 * opposed to a proxy profile's catalogue. Only a harness has a configuration
 * of its own to fall back on. A list not read yet counts as the harness's.
 */
export function isNativeList(catalog: HarnessModelCatalog | undefined): boolean {
  return catalog?.source.kind !== "proxy";
}

/**
 * The model a form sends for `model`.
 *
 * Whether the person touched the field decides it, not what the list says. A
 * model they picked is sent as it is. On the harness's own list an untouched
 * field sends the placeholder whatever it shows (the reported default, or the
 * first model when the harness names none), so the harness resolves its own
 * configuration when the session starts: a model set only in a project's
 * settings, which no probe sees, still applies. A proxy catalogue has no
 * configuration behind it (the daemon refuses the placeholder there), so it
 * sends the model shown.
 */
export function modelToSend(model: string, picked: boolean, native: boolean): string {
  const trimmed = model.trim();
  if (picked || trimmed === "" || !native) return trimmed;
  return HARNESS_DEFAULT_MODEL;
}

/**
 * The model a thread is shown on (a label, never sent): what its session
 * reported running when that differs from the selection, else its selected
 * model, else for a thread left on the `default` placeholder the model the
 * harness reports as its default, else the placeholder as it is.
 */
export function shownModel(
  model: string,
  models: readonly HarnessModel[],
  reported?: string | null,
): string {
  const running = reported?.trim();
  if (running) return running;
  if (!isModelPlaceholder(model)) return model;
  return preferredModel(models) || model;
}

/**
 * A new host or harness: start over on that harness's preferred model, or on
 * `inherited` (a parent thread's model on the same harness), which stands as
 * if the person had chosen it.
 */
export function choiceForTarget(
  models: readonly HarnessModel[],
  inherited?: string | null,
): ModelChoice {
  // A parent left on the old `default` placeholder starts on the harness's
  // default like any new form.
  if (inherited && !isModelPlaceholder(inherited)) return pickModel(inherited);
  return { model: preferredModel(models), picked: false };
}

/**
 * The detected list changed: follow it unless the person already chose. An
 * `inherited` model that was held back until the list offered it (a parent's
 * model on another computer, which may not run it) is taken once it does.
 */
export function choiceForCatalog(
  choice: ModelChoice,
  models: readonly HarnessModel[],
  inherited?: string | null,
): ModelChoice {
  if (choice.picked) return choice;
  if (
    inherited &&
    !isModelPlaceholder(inherited) &&
    models.some((entry) => entry.id === inherited)
  ) {
    return pickModel(inherited);
  }
  const model = preferredModel(models);
  return model === choice.model ? choice : { model, picked: false };
}

/**
 * The person picked or typed a model. Even a cleared field is theirs: a later
 * catalogue never refills it under their cursor, and Start stays disabled
 * until they choose again.
 */
export function pickModel(model: string): ModelChoice {
  return { model, picked: true };
}

/**
 * The form state for one picker. `target` names everything that resets the
 * choice (host, harness, agent, a dialog reopening); a new value starts over,
 * on `inherited` when one is given.
 *
 * The choice is derived while rendering (React's "adjust state when a prop
 * changes" pattern), so a new harness never renders with the old one's model.
 */
export function useModelChoice(
  harness: HarnessKind,
  agentId: string | null,
  target: string,
  inherited?: string | null,
  /** Another computer's list for this harness, when the choice runs there. */
  listed?: HarnessModel[] | null,
): {
  model: string;
  picked: boolean;
  /**
   * Chooses `model`. With `forTarget` the choice is held for that target
   * instead (a harness picked together with its model), so the reset the new
   * target brings does not throw the pick away.
   */
  pick: (model: string, forTarget?: string) => void;
} {
  const here = useHarnessModels(harness, agentId);
  const models = listed ?? here;
  const [held, setHeld] = useState(() => ({
    target,
    choice: choiceForTarget(models, inherited),
  }));

  let current = held;
  if (held.target !== target) {
    current = { target, choice: choiceForTarget(models, inherited) };
  } else {
    const next = choiceForCatalog(held.choice, models, inherited);
    if (next !== held.choice) current = { target, choice: next };
  }
  if (current !== held) setHeld(current);

  return {
    model: current.choice.model,
    picked: current.choice.picked,
    pick: (model, forTarget) => setHeld({ target: forTarget ?? target, choice: pickModel(model) }),
  };
}
