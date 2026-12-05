import { useState } from "react";

import type { HarnessKind, HarnessModel } from "@/gen";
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
 * The model a form sends for `model`.
 *
 * A model the person picked is sent as it is. A form they did not touch shows
 * the harness's reported default but sends the placeholder instead, so the
 * harness resolves its own configuration when the session starts: what a
 * probe cannot see (a model set only in a project's Claude Code settings) and
 * what changed since the list was read still apply. A list that marks no
 * default (a proxy catalogue, a harness that names none) sends the model shown,
 * since that is what the form says will run.
 */
export function modelToSend(
  model: string,
  picked: boolean,
  models: readonly HarnessModel[],
): string {
  const trimmed = model.trim();
  if (picked || trimmed === "") return trimmed;
  const marked = realModels(models).find((entry) => entry.is_default)?.id;
  return marked === trimmed ? HARNESS_DEFAULT_MODEL : trimmed;
}

/**
 * The model a thread is shown on: its own, or for a thread an older client
 * left on the `default` placeholder, the model the harness reports as its
 * default (what that thread runs), else the placeholder as it is.
 */
export function shownModel(model: string, models: readonly HarnessModel[]): string {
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

/** The detected list changed: follow it unless the person already chose. */
export function choiceForCatalog(
  choice: ModelChoice,
  models: readonly HarnessModel[],
): ModelChoice {
  if (choice.picked) return choice;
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
  const models = useHarnessModels(harness, agentId);
  const [held, setHeld] = useState(() => ({
    target,
    choice: choiceForTarget(models, inherited),
  }));

  let current = held;
  if (held.target !== target) {
    current = { target, choice: choiceForTarget(models, inherited) };
  } else {
    const next = choiceForCatalog(held.choice, models);
    if (next !== held.choice) current = { target, choice: next };
  }
  if (current !== held) setHeld(current);

  return {
    model: current.choice.model,
    picked: current.choice.picked,
    pick: (model, forTarget) => setHeld({ target: forTarget ?? target, choice: pickModel(model) }),
  };
}
