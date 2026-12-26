/**
 * rein's shortcuts while a tab's page has the keyboard (ADR-259).
 *
 * A tab's page is a native webview beside this view, so its keys never get
 * here. The Browser tab names the chords it wants, and the shell takes those
 * before the page sees them (`browser_keys.rs`): a few of the app's commands,
 * at whatever keys the person gave them, and the browser's own address bar,
 * reload, new tab, close tab and find on page. Everything else stays the
 * page's.
 *
 * No approval, composer or thread action is among them: a page's own form may
 * well use ⌘Enter, and a press meant for it must never answer an agent.
 */

import { useEffect } from "react";
import { runCommand } from "@/hooks/use-keyboard-shortcuts";
import { useLatest } from "@/hooks/use-latest";
import {
  bindingFor,
  type CommandId,
  chordFromEvent,
  commandForBinding,
  formatChord,
  useKeybindingsVersion,
} from "@/lib/keybindings";
import { browserBridge } from "./controller";

/** What the Browser tab does itself. */
export type PaneKey =
  | "address"
  | "reload"
  | "newTab"
  | "closeTab"
  | "find"
  | "findNext"
  | "findPrevious";

/** Whether the page can be searched now, and whether its find bar is open. */
export type FindState = "off" | "ready" | "open";

/** The keys every browser has for them; here they come before the app's. */
const PANE_KEYS: Readonly<Record<string, PaneKey>> = {
  "mod+l": "address",
  "mod+r": "reload",
  "mod+t": "newTab",
  "mod+w": "closeTab",
};

/** Those keys, with find on page's while they do something (ADR-271). */
function paneKeys(find: FindState): Readonly<Record<string, PaneKey>> {
  if (find === "off") return PANE_KEYS;
  const keys = { ...PANE_KEYS, "mod+f": "find" } as const;
  return find === "open" ? { ...keys, "mod+g": "findNext", "mod+shift+g": "findPrevious" } : keys;
}

/** Keys that leave the person in the page. */
const STAY: ReadonlySet<PaneKey> = new Set<PaneKey>(["reload", "findNext", "findPrevious"]);

/** The app's commands that also run from a page. */
const APP_COMMANDS: ReadonlySet<CommandId> = new Set<CommandId>([
  "palette.toggle",
  "thread.new",
  "settings.open",
  "nav.inbox",
  "nav.pulls",
  "nav.issues",
  "nav.usage",
  "nav.tools",
  "focus.next",
  "focus.previous",
  "thread.next",
  "thread.previous",
  "thread.recent",
  "turn.interrupt",
  "panel.toggle",
  "panel.changes",
  "panel.subagents",
  "panel.files",
  "panel.maximize",
  "terminal.toggle",
]);

/** Editing keys a page always keeps, whatever command was moved onto one. */
const PAGE_KEYS: ReadonlySet<string> = new Set([
  "mod+a",
  "mod+c",
  "mod+v",
  "mod+shift+v",
  "mod+x",
  "mod+z",
  "mod+shift+z",
  "mod+y",
  "mod+enter",
  "mod+backspace",
  "mod+delete",
  "mod+arrowleft",
  "mod+arrowright",
  "mod+arrowup",
  "mod+arrowdown",
]);

/** The chords to take from a page; true gives this view the keyboard first. */
export function pageChords(find: FindState = "off"): Record<string, boolean> {
  const chords: Record<string, boolean> = {};
  for (const id of APP_COMMANDS) {
    const binding = bindingFor(id);
    if (binding.startsWith("mod+") && !PAGE_KEYS.has(binding)) chords[binding] = true;
  }
  for (const [chord, key] of Object.entries(paneKeys(find))) chords[chord] = !STAY.has(key);
  return chords;
}

/** What a chord the shell took does. */
export function actionOf(
  chord: string,
  find: FindState = "off",
): { pane: PaneKey } | { command: CommandId } | null {
  const pane = paneKeys(find)[chord];
  if (pane) return { pane };
  const command = commandForBinding(chord);
  return command && APP_COMMANDS.has(command) ? { command } : null;
}

/**
 * Runs the shortcuts of a Browser tab on screen: those the shell takes from
 * its page, and the browser's own while the focus is in `root`, its bar.
 */
export function useBrowserKeys(
  enabled: boolean,
  root: HTMLElement | null,
  onPaneKey: (key: PaneKey) => void,
  find: FindState = "off",
): void {
  const latest = useLatest(onPaneKey);
  const latestFind = useLatest(find);
  const version = useKeybindingsVersion();
  // biome-ignore lint/correctness/useExhaustiveDependencies: `version` changes when a binding does
  useEffect(() => {
    if (!enabled) return;
    // An older shell takes no keys: the page keeps them, as before.
    void browserBridge()
      ?.keys(pageChords(find))
      .catch(() => undefined);
  }, [enabled, version, find]);

  useEffect(() => {
    if (!enabled) return;
    const bridge = browserBridge();
    const off = bridge?.listen((event) => {
      if (event.kind !== "key") return;
      const action = actionOf(event.chord, latestFind.current);
      if (!action) return;
      if ("pane" in action) latest.current(action.pane);
      else runCommand(action.command);
    });
    return () => {
      off?.();
      void bridge?.keys({}).catch(() => undefined);
    };
  }, [enabled]);

  useEffect(() => {
    if (!enabled || !root) return;
    const onKey = (event: KeyboardEvent) => {
      const chord = chordFromEvent(event);
      const key = chord ? paneKeys(latestFind.current)[formatChord(chord)] : undefined;
      if (!key) return;
      event.preventDefault();
      if (!event.repeat) latest.current(key);
    };
    root.addEventListener("keydown", onKey);
    return () => root.removeEventListener("keydown", onKey);
  }, [enabled, root]);
}
