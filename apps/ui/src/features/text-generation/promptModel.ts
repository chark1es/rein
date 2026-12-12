import type { HarnessKind } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { LOCAL_MACHINE } from "@/lib/store/machines";

export type PromptModel =
  | { harness: HarnessKind; model: string }
  | { generator_id: string; model: string };

// A generator id only means something on the machine that issued it.
function storageKey(machine: string | null) {
  return `rein.chat.promptModel.${machine ?? LOCAL_MACHINE}`;
}

export function readPromptModel(machine: string | null): PromptModel | null {
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey(machine)) ?? "null");
    if (typeof saved?.model !== "string" || !saved.model.trim()) return null;
    if (typeof saved.generator_id === "string" && saved.generator_id) {
      return { generator_id: saved.generator_id, model: saved.model };
    }
    if (Object.hasOwn(HARNESS_LABELS, saved.harness)) {
      return { harness: saved.harness, model: saved.model };
    }
  } catch {
    // Missing storage or an old preference follows the composer.
  }
  return null;
}

export function savePromptModel(machine: string | null, value: PromptModel | null): void {
  if (value) localStorage.setItem(storageKey(machine), JSON.stringify(value));
  else localStorage.removeItem(storageKey(machine));
}

function instructionsKey(machine: string | null) {
  return `rein.chat.promptInstructions.${machine ?? LOCAL_MACHINE}`;
}

export function readPromptInstructions(machine: string | null): string | null {
  try {
    const value = localStorage.getItem(instructionsKey(machine));
    return value?.trim() ? value : null;
  } catch {
    return null;
  }
}

export function savePromptInstructions(machine: string | null, value: string): void {
  if (value.trim()) localStorage.setItem(instructionsKey(machine), value);
  else localStorage.removeItem(instructionsKey(machine));
}
