import { useState } from "react";

/**
 * The picked thinking level: a level the harness names, or `null` for none
 * (the harness decides). `null` rather than a word, because an agent may name
 * a level anything, `default` included. No picker offers `null` as a choice:
 * a form starts on the model's reported default level, and a model that
 * reports none starts unset until the person picks one.
 */
export type EffortLevel = string | null;

/**
 * The level a picker keeps when the offered levels change (a new model,
 * harness or agent): the chosen one while it is still offered, else none.
 * Levels match case-insensitively, as the daemon does, and the kept level
 * takes the spelling now on offer.
 */
export function keptEffort(current: EffortLevel, offered: readonly string[]): EffortLevel {
  if (current === null) return null;
  const wanted = current.toLowerCase();
  return offered.find((level) => level.toLowerCase() === wanted) ?? null;
}

/**
 * The thinking level a new-thread form will start with.
 *
 * It shows `preferred`, the level the chosen model reports as its default
 * (when it is offered), and keeps the person's choice while the offered
 * levels still include it; a new model whose levels drop the choice starts
 * over on its own default. The level is derived while rendering, so a model
 * that does not offer the old choice never renders with it.
 *
 * `picked` says whether the level shown is the person's choice. A form sends
 * only a picked level; the default it shows is left to the harness, which
 * resolves its own configuration (Codex's `model_reasoning_effort`, say).
 */
export function useEffortChoice(
  efforts: readonly string[],
  preferred?: string | null,
): [level: EffortLevel, choose: (level: EffortLevel) => void, picked: boolean] {
  const [held, setHeld] = useState<EffortLevel>(null);
  const kept = keptEffort(held, efforts);
  if (kept !== held) setHeld(kept);
  return [kept ?? keptEffort(preferred ?? null, efforts), setHeld, kept !== null];
}
