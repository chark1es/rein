/**
 * The capture shortcut's rules, as the view checks them before the shell
 * does (ADR-154). The same rules as `capture/settings.rs`: Cmd/Ctrl plus
 * Shift or Alt (or both) and a letter, digit or F1–F12; on a Mac, not the
 * system's Cmd+Shift+3–6 screenshot chords. A chord one of rein's own
 * commands uses is refused too: a global shortcut takes the keys before
 * rein's window sees them.
 */

import {
  type CommandId,
  commandClaiming,
  commandForBinding,
  parseChord,
  setGlobalShortcut,
} from "@/lib/keybindings";
import type { CaptureStatus, ShortcutProblem } from "@/lib/platform/windowCapture";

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

/**
 * Where the capture shortcut stands, as Settings and the Keyboard shortcuts
 * dialog show it:
 *
 * - `live`: it works; `chord` is the keys it holds in rein's form (null when
 *   they are keys no rein command can use, such as Super), and `desktop` the
 *   Wayland desktop's own description of them;
 * - `pending`: the Wayland desktop has not answered yet, so nothing works;
 * - `clash`: the desktop bound keys one of rein's commands uses;
 * - `unverified`: the desktop bound keys rein cannot read, so it cannot check
 *   them against its own;
 * - `unavailable`: another app holds it, or the desktop did not bind it;
 * - `off`: capture is off, or this computer cannot capture.
 */
export type CaptureShortcutState =
  | { kind: "off" }
  | { kind: "unavailable" }
  | { kind: "pending" }
  | { kind: "live"; chord: string | null; desktop: string | null }
  | { kind: "clash"; command: CommandId; desktop: string }
  | { kind: "unverified"; desktop: string };

export function captureShortcutState(
  status: CaptureStatus | null | undefined,
): CaptureShortcutState {
  if (!status?.supported || !status.settings.enabled) return { kind: "off" };
  const error = status.shortcut_error;
  if (error === "taken" || error === "declined" || error === "portal_unavailable") {
    return { kind: "unavailable" };
  }
  if (status.registrar !== "portal") {
    return { kind: "live", chord: status.settings.shortcut, desktop: null };
  }
  // The portal: only what the desktop said it bound counts, never the
  // chord rein asked for.
  const portal = status.portal;
  if (portal?.state !== "bound") return { kind: "pending" };
  if (!portal.verified) return { kind: "unverified", desktop: portal.trigger };
  if (portal.chord) {
    const command = commandClaiming(portal.chord);
    if (command) return { kind: "clash", command, desktop: portal.trigger };
  }
  return { kind: "live", chord: portal.chord, desktop: portal.trigger };
}

/**
 * Keeps the keybinding registry's reserved chord in step with the shell:
 * while the shortcut is live, no command may be rebound or reset onto the
 * keys it really holds (on Wayland, the ones the desktop bound). Nothing is
 * reserved while it is pending, clashes or cannot be checked.
 */
export function reserveCaptureChord(status: CaptureStatus | null | undefined): void {
  const state = captureShortcutState(status);
  setGlobalShortcut(state.kind === "live" ? state.chord : null);
}
