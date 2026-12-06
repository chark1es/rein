import type { HarnessKind } from "@/gen";

/**
 * The model id that tells the daemon to pass the harness no model, so the
 * harness resolves its own configuration when the session starts. It is a
 * wire value, never offered in a picker and never a model rein names.
 */
export const HARNESS_DEFAULT_MODEL = "default";

/**
 * Whether `id` is a placeholder rather than a model: blank, or the `default`
 * alias an older daemon listed first (and an older thread may still carry).
 * Pickers never offer one; the daemon still runs a thread on one on the
 * harness's own configuration.
 */
export function isModelPlaceholder(id: string): boolean {
  const trimmed = id.trim();
  return trimmed === "" || trimmed.toLowerCase() === "default";
}

/** What a harness can reason with, as its own CLI names it. */
export type ThinkingSupport = {
  /** Short label for the kind of control the harness offers. */
  kind: string;
  levels: string[];
};

/**
 * The reasoning control each harness offers when the chosen model reports no
 * levels of its own (a proxy-routed list, or an id typed by hand). The model
 * list itself always comes from the harness: rein names no model here.
 */
export const HARNESS_THINKING: Record<HarnessKind, ThinkingSupport | null> = {
  claude_code: { kind: "Effort", levels: ["low", "medium", "high", "xhigh", "max"] },
  codex: {
    kind: "Reasoning effort",
    levels: ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
  },
  // OpenCode's per-model variants are not a thread-level effort control.
  opencode: null,
  // Antigravity encodes the thinking level in the model id itself.
  antigravity: { kind: "Thinking level (part of the model)", levels: [] },
  // A local ACP command names its own effort option at session start.
  acp: null,
};

/**
 * Harnesses to offer: those whose CLI was detected. `installed` is the
 * daemon's detection list (null while it is unknown); `hostHarnesses` is what
 * the host advertises. A harness must be detected, so nothing is offered
 * until detection answers, and it must also be on the host's list when the
 * host names one.
 */
export function detectedHarnesses(
  all: HarnessKind[],
  installed: HarnessKind[] | null,
  hostHarnesses: HarnessKind[] | undefined,
): HarnessKind[] {
  if (installed === null) return [];
  return all.filter(
    (harness) =>
      installed.includes(harness) &&
      (!hostHarnesses || hostHarnesses.length === 0 || hostHarnesses.includes(harness)),
  );
}
