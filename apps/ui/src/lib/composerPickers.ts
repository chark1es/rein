/**
 * Picker chords (T3 Code's Cmd+Shift+M/E/G/X/H, remapped where rein already
 * uses the chord; see `lib/keybindings.ts`). The shortcut dispatcher asks the
 * composer on screen to open a picker; the picker that can answer marks the
 * request handled, so a chord with nothing to open is left to the browser
 * or the field (ADR-111).
 */
import { useEffect, useRef } from "react";

import type { CommandId } from "@/lib/keybindings";

export type ComposerPicker = "model" | "effort" | "branch" | "workspaceMode" | "host";

export const COMPOSER_PICKERS = {
  "composer.modelPicker": "model",
  "composer.effortPicker": "effort",
  "composer.branch": "branch",
  "composer.workspaceMode": "workspaceMode",
  "composer.hostPicker": "host",
} as const satisfies Partial<Record<CommandId, ComposerPicker>>;

const EVENT = "rein:composer-picker";

type PickerRequest = { picker: ComposerPicker; handled: boolean };

/** Asks the composer on screen to open `picker`; true when one did. */
export function requestComposerPicker(picker: ComposerPicker): boolean {
  if (typeof window === "undefined") return false;
  const detail: PickerRequest = { picker, handled: false };
  window.dispatchEvent(new CustomEvent<PickerRequest>(EVENT, { detail }));
  return detail.handled;
}

/**
 * Opens a picker when its chord is pressed, while `active` (the composer
 * that owns it is the one on screen). `open` returns false when it cannot
 * open now (nothing to choose), so the chord falls through.
 */
export function useComposerPicker(
  pickers: readonly ComposerPicker[],
  active: boolean,
  open: (picker: ComposerPicker) => boolean,
): void {
  const latest = useRef(open);
  latest.current = open;
  const key = pickers.join(",");
  // biome-ignore lint/correctness/useExhaustiveDependencies: `key` stands for `pickers`.
  useEffect(() => {
    if (!active) return;
    const wanted = new Set(key.split(","));
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<PickerRequest>).detail;
      if (!detail || detail.handled || !wanted.has(detail.picker)) return;
      if (latest.current(detail.picker)) detail.handled = true;
    };
    window.addEventListener(EVENT, handler);
    return () => window.removeEventListener(EVENT, handler);
  }, [active, key]);
}
