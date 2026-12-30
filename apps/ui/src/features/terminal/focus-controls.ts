import { i18n } from "@/lib/i18n";
import { bindingFor, chordFromEvent, chordText, matchCommand } from "@/lib/keybindings";

/**
 * "Focus terminal controls" (ADR-063): xterm keeps Tab and Shift+Tab for the
 * shell, so a keyboard user needs a chord to get from the terminal back to
 * its list and new-terminal control. Each visible terminal panel registers
 * how to do that; the command picks the panel that holds focus, else the
 * first visible one.
 */
type Controls = {
  /** The panel's root, to tell which panel holds focus. */
  root: HTMLElement;
  /**
   * Moves focus to the active terminal's row, or to "+" when there is none;
   * `false` when neither is there.
   */
  focus: () => boolean;
};

const panels = new Set<Controls>();

/** Registers a visible panel; returns the unregister function. */
export function registerTerminalControls(controls: Controls): () => void {
  panels.add(controls);
  return () => {
    panels.delete(controls);
  };
}

/**
 * Runs the command; `false` (the key is left alone) when no terminal panel
 * is shown, a modal dialog is open, or the panel has nothing to focus.
 */
export function focusTerminalControls(): boolean {
  if (typeof document === "undefined") return false;
  // Focus must not leave a modal: the command palette, the shortcuts dialog,
  // any dialog or alert dialog.
  if (document.querySelector('[aria-modal="true"]')) return false;
  const active = document.activeElement;
  const all = [...panels];
  const target =
    all.find((controls) => active !== null && controls.root.contains(active)) ?? all[0];
  return target ? target.focus() : false;
}

/** The focus-controls chord as text ("Ctrl+Shift+F6"), or `""` when unbound. */
export function focusControlsText(): string {
  return chordText(bindingFor("terminal.focusControls"));
}

/**
 * The way out of the terminal, for its input's description and its hint:
 * the chord, or where to set one when every default is taken.
 */
export function focusControlsHint(): { shortcut: string; text: string } {
  const shortcut = focusControlsText();
  return shortcut
    ? { shortcut, text: i18n.t("threadShell:terminal.reachControlsText", { shortcut }) }
    : {
        shortcut: "",
        text: i18n.t("threadShell:terminal.setControls"),
      };
}

/**
 * Whether xterm must leave `event` alone because it takes focus out of the
 * terminal: the "focus terminal controls" chord, which the app's shortcut
 * handler runs, or, only while that command has no chord at all, Shift+Tab,
 * which runs the command here. Plain Tab, and Shift+Tab while a chord is
 * bound, stay with the shell.
 */
export function leavesTerminal(event: KeyboardEvent): boolean {
  if (isFocusControlsChord(event)) return true;
  const shiftTab =
    event.key === "Tab" && event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey;
  if (!shiftTab || bindingFor("terminal.focusControls") !== "") return false;
  // Moved: keep the browser from moving focus again. Not moved (a modal is
  // open): the browser's own Shift+Tab still leaves xterm.
  if (event.type === "keydown" && focusTerminalControls()) event.preventDefault();
  return true;
}

/** Whether a key event is the "focus terminal controls" chord (any phase). */
export function isFocusControlsChord(event: KeyboardEvent): boolean {
  const chord = chordFromEvent(event);
  return chord !== null && matchCommand(chord) === "terminal.focusControls";
}
