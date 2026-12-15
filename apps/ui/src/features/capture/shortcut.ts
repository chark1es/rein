/**
 * The capture shortcut's rules, as the view checks them before the shell
 * does (ADR-154). The same rules as `capture/settings.rs`: Cmd/Ctrl plus
 * Shift or Alt (or both) and a letter, digit or F1–F12; on a Mac, not the
 * system's Cmd+Shift+3–6 screenshot chords. A chord one of rein's own
 * commands uses is refused too: a global shortcut takes the keys before
 * rein's window sees them.
 */

import { type CommandId, commandForBinding, parseChord } from "@/lib/keybindings";
import type { ShortcutProblem } from "@/lib/platform/windowCapture";

export type CaptureShortcutCheck =
  | { ok: true }
  | { ok: false; problem: ShortcutProblem }
  | { ok: false; problem: "in_app"; command: CommandId };

function supportedKey(key: string): boolean {
  return /^[a-z0-9]$/.test(key) || /^f([1-9]|1[0-2])$/.test(key);
}

export function checkCaptureShortcut(binding: string, apple: boolean): CaptureShortcutCheck {
  const chord = parseChord(binding);
  if (!chord?.mod) return { ok: false, problem: "malformed" };
  if (!supportedKey(chord.key)) return { ok: false, problem: "unsupported_key" };
  if (!chord.shift && !chord.alt) return { ok: false, problem: "needs_second_modifier" };
  if (apple && chord.shift && !chord.alt && /^[3-6]$/.test(chord.key)) {
    return { ok: false, problem: "system_screenshot" };
  }
  const command = commandForBinding(binding);
  if (command) return { ok: false, problem: "in_app", command };
  return { ok: true };
}
