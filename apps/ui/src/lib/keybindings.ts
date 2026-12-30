import { useSyncExternalStore } from "react";
import { isHostedWeb } from "@/lib/platform/hosted";
import { recordIn } from "@/lib/sharedKey";
import { storedSetting } from "@/lib/storedSetting";

/**
 * Every app shortcut is a modifier chord: Cmd on Apple platforms, Ctrl
 * elsewhere, plus optional Shift/Alt and one key. Single-key shortcuts are
 * not allowed, so typing in any field can never trigger a command.
 *
 * Bindings are stored as `mod+shift+alt+key` strings (modifiers in that
 * order, key lowercase). People can rebind any command in Settings →
 * Shortcuts; overrides live in localStorage on this device.
 */

export type Chord = { mod: boolean; shift: boolean; alt: boolean; key: string };

export type CommandGroup = "General" | "Navigate" | "Thread" | "Panels";

export type CommandId =
  | "palette.toggle"
  | "shortcuts.open"
  | "thread.new"
  | "theme.toggle"
  | "settings.open"
  | "sidebar.toggle"
  | "panel.toggle"
  | "view.toggle"
  | "nav.inbox"
  | "nav.pulls"
  | "nav.issues"
  | "nav.usage"
  | "nav.tools"
  | "thread.next"
  | "thread.previous"
  | "thread.recent"
  | "thread.reply"
  | "thread.permissions"
  | "approval.approve"
  | "approval.deny"
  | "turn.interrupt"
  | "turn.next"
  | "turn.previous"
  | "thread.settle"
  | "thread.snooze"
  | "thread.pin"
  | "thread.undo"
  | "guest.share"
  | "terminal.toggle"
  | "terminal.focusControls"
  | "panel.changes"
  | "panel.subagents"
  | "panel.files"
  | "composer.attach"
  | "composer.stash"
  | "composer.startInBackground"
  | "composer.modelPicker"
  | "composer.effortPicker"
  | "composer.branch"
  | "composer.workspaceMode"
  | "composer.hostPicker"
  | "composer.dictate"
  | "thread.steerQueuedMessage"
  | "thread.editQueuedMessage"
  | "thread.find"
  | "nav.back"
  | "nav.forward"
  | "focus.next"
  | "focus.previous"
  | "panel.maximize"
  | "appearance.reset";

/**
 * A command's name is not kept here: it lives once, per language, in the
 * `commands` catalogue (`commands:names.<id>`), which the command palette,
 * Settings → Shortcuts and the shortcuts dialog all read through
 * `commandName`. A command without a name fails `bun run typecheck`.
 */
export type CommandSpec = {
  id: CommandId;
  group: CommandGroup;
  binding: string;
  /** Fires while focus is in a text field or editor. */
  inInputs: boolean;
  /**
   * Allows a chord without Cmd/Ctrl, as long as Option/Alt is held.
   *
   * `Alt+Up` is a text-editing key in most fields, so it is only offered by a
   * command whose own handler decides when it applies (the composer's cursor is
   * at the start).
   */
  allowBareAlt?: boolean;
  /**
   * Chords to fall back on, in order, when a binding saved on another command
   * already uses `binding`. For a command that must always have a chord
   * (the only keyboard way out of the terminal). None may be another
   * command's default.
   */
  fallbacks?: readonly string[];
  /**
   * The default in the hosted web app (ADR-098), when `binding` is a chord a
   * browser keeps or uses for something people rely on
   * ({@link BROWSER_DENIED}): a new window, the address bar, downloads and
   * the like. Like T3 Code's web build, the command moves instead of
   * silently doing nothing. Builds served at `/` (`vite dev`, a
   * daemon-served page) stand in for the desktop and keep `binding`.
   */
  webBinding?: string;
};

/**
 * Chords a page can't intercept in at least one of Chrome, Edge, Firefox and
 * Safari on Windows, Linux or macOS: the browser or the OS handles them
 * before the page sees them, or ignores the page's `preventDefault`. New,
 * closed and reopened windows and tabs, tab switching, private windows,
 * quitting, devtools, and macOS's hide, minimize, window cycling (⌘\`) and
 * screenshots. The audit behind this list is in ADR-098.
 */
export const BROWSER_RESERVED: ReadonlySet<string> = new Set([
  "mod+n",
  "mod+shift+n",
  "mod+t",
  "mod+shift+t",
  "mod+w",
  "mod+shift+w",
  "mod+q",
  "mod+shift+q",
  "mod+tab",
  "mod+shift+tab",
  "mod+pageup",
  "mod+pagedown",
  "mod+1",
  "mod+2",
  "mod+3",
  "mod+4",
  "mod+5",
  "mod+6",
  "mod+7",
  "mod+8",
  "mod+9",
  "mod+shift+p",
  "mod+shift+i",
  "mod+shift+j",
  "mod+shift+c",
  "mod+alt+i",
  "mod+alt+j",
  "mod+alt+c",
  "mod+shift+alt+i",
  "mod+m",
  "mod+h",
  "mod+`",
  "mod+shift+`",
  "mod+shift+3",
  "mod+shift+4",
  "mod+shift+5",
  "mod+space",
  "mod+alt+space",
]);

/**
 * Chords a page may take with `preventDefault`, but whose browser action
 * people rely on, so a page that took them would get in the way: the
 * address bar, reload, find next and previous, zoom, history, downloads,
 * view source, bookmark managers, clearing browsing data, and the tab
 * switching ⌘⇧[ ] and ⌘⌥← → on macOS.
 */
export const BROWSER_CONFLICTS: ReadonlySet<string> = new Set([
  "mod+l",
  "mod+r",
  "mod+shift+r",
  "mod+f5",
  "mod+g",
  "mod+shift+g",
  "mod+f",
  "mod+=",
  "mod+-",
  "mod+0",
  "mod+y",
  "mod+j",
  "mod+alt+l",
  "mod+u",
  "mod+alt+u",
  "mod+shift+o",
  "mod+alt+b",
  "mod+shift+b",
  "mod+shift+delete",
  "mod+shift+backspace",
  "mod+shift+[",
  "mod+shift+]",
  "mod+alt+arrowleft",
  "mod+alt+arrowright",
]);

/** What the hosted app never offers as a default and Settings refuses there. */
export const BROWSER_DENIED: ReadonlySet<string> = new Set([
  ...BROWSER_RESERVED,
  ...BROWSER_CONFLICTS,
]);

/**
 * Chords the app binds that also run a browser action a page may cancel:
 * search (`mod+k`, `mod+e`), print, save, bookmarks, Back and Forward on
 * macOS (`mod+[`, `mod+]`), stop loading (`mod+.`), preferences on macOS
 * (`mod+,`), and browser panels such as tab search, profiles and add-ons.
 * The hosted app cancels them whenever they reach one of its commands, even
 * when the command has nothing to do at that moment, so the browser's action
 * never runs instead.
 */
export const BROWSER_PREVENTABLE: ReadonlySet<string> = new Set([
  "mod+k",
  "mod+e",
  "mod+p",
  "mod+s",
  "mod+o",
  "mod+d",
  "mod+b",
  "mod+,",
  "mod+.",
  "mod+[",
  "mod+]",
  "mod+shift+a",
  "mod+shift+d",
  "mod+shift+h",
  "mod+shift+l",
  "mod+shift+m",
  "mod+shift+s",
  "mod+shift+u",
]);

/** Whether the hosted app must cancel the browser's own action for `binding`. */
export function claimsBrowserChord(binding: string): boolean {
  return isHostedWeb() && BROWSER_PREVENTABLE.has(binding);
}

/** A command's default here: its web chord in the hosted app, else its own. */
export function defaultBinding(spec: CommandSpec): string {
  return isHostedWeb() && spec.webBinding ? spec.webBinding : spec.binding;
}

export const COMMANDS: readonly CommandSpec[] = [
  {
    id: "palette.toggle",
    group: "General",
    binding: "mod+k",
    inInputs: true,
  },
  {
    id: "shortcuts.open",
    group: "General",
    binding: "mod+/",
    inInputs: false,
  },
  {
    id: "thread.new",
    group: "General",
    binding: "mod+shift+n",
    webBinding: "mod+shift+alt+n",
    inInputs: true,
  },
  { id: "settings.open", group: "General", binding: "mod+,", inInputs: true },
  {
    id: "theme.toggle",
    group: "General",
    binding: "mod+shift+l",
    inInputs: true,
  },
  {
    id: "nav.inbox",
    group: "Navigate",
    binding: "mod+shift+h",
    inInputs: true,
  },
  {
    id: "nav.pulls",
    group: "Navigate",
    binding: "mod+shift+p",
    webBinding: "mod+shift+alt+p",
    inInputs: true,
  },
  {
    id: "nav.issues",
    group: "Navigate",
    binding: "mod+shift+i",
    webBinding: "mod+shift+alt+x",
    inInputs: true,
  },
  {
    id: "nav.usage",
    group: "Navigate",
    binding: "mod+shift+u",
    inInputs: true,
  },
  {
    id: "nav.tools",
    group: "Navigate",
    binding: "mod+shift+m",
    inInputs: true,
  },
  {
    // Back and Forward through the pages visited (T3's Cmd+[ and Cmd+],
    // which are Previous and Next turn here). In a browser the chords switch
    // tabs on macOS, so the hosted app uses Alt with the brackets instead.
    id: "nav.back",
    group: "Navigate",
    binding: "mod+alt+arrowleft",
    webBinding: "mod+alt+[",
    inInputs: false,
  },
  {
    id: "nav.forward",
    group: "Navigate",
    binding: "mod+alt+arrowright",
    webBinding: "mod+alt+]",
    inInputs: false,
  },
  {
    // Moves focus between the sidebar, the conversation, the composer and the
    // right panel (T3's F6). Chords only: Cmd/Ctrl+Shift+F6 already leaves
    // the terminal, so the reverse direction is F7, not Shift.
    id: "focus.next",
    group: "Navigate",
    binding: "mod+f6",
    inInputs: true,
  },
  {
    id: "focus.previous",
    group: "Navigate",
    binding: "mod+f7",
    inInputs: true,
  },
  {
    id: "thread.next",
    group: "Navigate",
    binding: "mod+alt+arrowdown",
    inInputs: true,
  },
  {
    id: "thread.recent",
    group: "Navigate",
    binding: "mod+alt+r",
    inInputs: true,
  },
  {
    id: "thread.previous",
    group: "Navigate",
    binding: "mod+alt+arrowup",
    inInputs: true,
  },
  {
    id: "thread.reply",
    group: "Thread",
    binding: "mod+l",
    webBinding: "mod+'",
    inInputs: true,
  },
  {
    // Find in the open thread, including folded tool output and rows scrolled
    // out of view. The IDE's editor keeps its own Cmd+F. A browser keeps
    // Cmd+F for its own find, so the hosted app adds Shift.
    id: "thread.find",
    group: "Thread",
    binding: "mod+f",
    webBinding: "mod+shift+f",
    inInputs: true,
  },
  {
    id: "thread.permissions",
    group: "Thread",
    binding: "mod+shift+a",
    inInputs: true,
  },
  {
    id: "approval.approve",
    group: "Thread",
    binding: "mod+enter",
    inInputs: false,
  },
  {
    id: "approval.deny",
    group: "Thread",
    binding: "mod+backspace",
    inInputs: false,
  },
  {
    id: "turn.interrupt",
    group: "Thread",
    binding: "mod+.",
    inInputs: true,
  },
  {
    id: "turn.previous",
    group: "Thread",
    binding: "mod+[",
    inInputs: false,
  },
  { id: "turn.next", group: "Thread", binding: "mod+]", inInputs: false },
  {
    id: "thread.settle",
    group: "Thread",
    binding: "mod+shift+s",
    inInputs: true,
  },
  {
    id: "thread.snooze",
    group: "Thread",
    binding: "mod+alt+s",
    inInputs: true,
  },
  {
    id: "thread.pin",
    group: "Thread",
    binding: "mod+alt+p",
    inInputs: true,
  },
  {
    id: "guest.share",
    group: "Thread",
    binding: "mod+alt+g",
    inInputs: true,
  },
  {
    // T3's thread.undo: right after an action it works even in a text field,
    // until another key is pressed; the handler leaves the key alone otherwise.
    id: "thread.undo",
    group: "Thread",
    binding: "mod+z",
    inInputs: true,
  },
  {
    id: "composer.attach",
    group: "Thread",
    binding: "mod+u",
    webBinding: "mod+shift+'",
    inInputs: true,
  },
  {
    // T3 Code's prompt stash. The composer handles it, so it applies only
    // there; the hosted app keeps the browser's Save Page from running.
    id: "composer.stash",
    group: "Thread",
    binding: "mod+s",
    inInputs: true,
  },
  {
    // T3's "start in background" on the new-thread draft: Cmd/Ctrl+Enter is
    // already send (and approve), so Alt joins it.
    id: "composer.startInBackground",
    group: "Thread",
    binding: "mod+alt+enter",
    inInputs: true,
  },
  {
    // T3 uses Cmd+Shift+M, which is Tools here.
    id: "composer.modelPicker",
    group: "Thread",
    binding: "mod+alt+m",
    inInputs: true,
  },
  {
    id: "composer.effortPicker",
    group: "Thread",
    binding: "mod+shift+e",
    inInputs: true,
  },
  {
    // Find Previous in a browser, so the hosted app adds Alt.
    id: "composer.branch",
    group: "Thread",
    binding: "mod+shift+g",
    webBinding: "mod+shift+alt+g",
    inInputs: true,
  },
  {
    id: "composer.workspaceMode",
    group: "Thread",
    binding: "mod+shift+x",
    inInputs: true,
  },
  {
    // T3 uses Cmd+Shift+H, which is the inbox here; ⌘⌥H hides other apps.
    id: "composer.hostPicker",
    group: "Thread",
    binding: "mod+shift+alt+h",
    inInputs: true,
  },
  {
    // T3 Code's dictation chord is Cmd+Shift+D, which rein gives the Changes
    // panel; V for voice is free in every browser and OS rein runs on.
    id: "composer.dictate",
    group: "Thread",
    binding: "mod+alt+v",
    inInputs: true,
  },
  {
    id: "thread.steerQueuedMessage",
    group: "Thread",
    binding: "mod+shift+enter",
    inInputs: true,
  },
  {
    id: "thread.editQueuedMessage",
    group: "Thread",
    binding: "alt+arrowup",
    inInputs: true,
    allowBareAlt: true,
  },
  {
    // Works while typing, as in T3 Code: on the start screen the composer
    // holds focus, and a collapsed sidebar must always come back. The
    // terminal keeps Ctrl+B (xterm handles the key before it reaches here).
    id: "sidebar.toggle",
    group: "Panels",
    binding: "mod+b",
    inInputs: true,
  },
  {
    id: "panel.toggle",
    group: "Panels",
    binding: "mod+alt+b",
    webBinding: "mod+shift+alt+b",
    inInputs: true,
  },
  {
    id: "view.toggle",
    group: "Panels",
    binding: "mod+e",
    inInputs: false,
  },
  {
    id: "terminal.toggle",
    group: "Panels",
    binding: "mod+`",
    webBinding: "mod+shift+.",
    inInputs: true,
  },
  {
    // From xterm (which keeps Tab and Shift+Tab for the shell) back to the
    // terminal list, or to "+" when there is none. F6 is the usual pane key;
    // readline and common shells leave Ctrl+Shift+F6 alone, and the terminal
    // controller lets this chord through to the app. It is the only way out
    // of xterm by keyboard, so it falls back to F7, then F8, if a saved
    // binding took F6. (Not Ctrl+Alt+F-keys: Linux switches consoles on them.)
    id: "terminal.focusControls",
    group: "Panels",
    binding: "mod+shift+f6",
    fallbacks: ["mod+shift+f7", "mod+shift+f8"],
    inInputs: true,
  },
  {
    id: "panel.changes",
    group: "Panels",
    binding: "mod+shift+d",
    inInputs: true,
  },
  {
    id: "panel.subagents",
    group: "Panels",
    binding: "mod+j",
    webBinding: "mod+\\",
    inInputs: false,
  },
  { id: "panel.files", group: "Panels", binding: "mod+p", inInputs: false },
  {
    // Fills the window with the right panel, opening it first if it is
    // closed; again puts it back beside the conversation.
    id: "panel.maximize",
    group: "Panels",
    binding: "mod+alt+e",
    inInputs: true,
  },
  {
    // The way back from a theme or custom CSS that broke the page
    // (ADR-150): Quiet, custom CSS off. Works from any field, since a broken
    // sheet may leave nothing else to click.
    id: "appearance.reset",
    group: "General",
    binding: "mod+shift+alt+0",
    inInputs: true,
  },
];

export const COMMAND_GROUPS: readonly CommandGroup[] = ["General", "Navigate", "Thread", "Panels"];

const SPEC = new Map(COMMANDS.map((command) => [command.id, command]));

export function commandSpec(id: CommandId): CommandSpec {
  const spec = SPEC.get(id);
  // i18n-ignore-next-line: CommandId is typed, so an unknown one is a bug
  if (!spec) throw new Error(`Unknown command ${id}`);
  return spec;
}

// ---------------------------------------------------------------------------
// Chords
// ---------------------------------------------------------------------------

const CODE_KEYS: Record<string, string> = {
  Backquote: "`",
  Minus: "-",
  Equal: "=",
  BracketLeft: "[",
  BracketRight: "]",
  Backslash: "\\",
  Semicolon: ";",
  Quote: "'",
  Comma: ",",
  Period: ".",
  Slash: "/",
  Enter: "enter",
  NumpadEnter: "enter",
  Backspace: "backspace",
  Delete: "delete",
  Space: "space",
  Tab: "tab",
  ArrowUp: "arrowup",
  ArrowDown: "arrowdown",
  ArrowLeft: "arrowleft",
  ArrowRight: "arrowright",
};

const MODIFIER_KEYS = new Set(["Control", "Meta", "Shift", "Alt", "AltGraph", "OS", "Hyper"]);

type KeyPress = Pick<KeyboardEvent, "code" | "key"> &
  Partial<Pick<KeyboardEvent, "altKey" | "shiftKey">>;

/** The punctuation {@link CODE_KEYS} names, as a layout may put it anywhere. */
const LAYOUT_PUNCTUATION = new Set(Object.values(CODE_KEYS).filter((key) => key.length === 1));

/**
 * The key a shortcut means, as the person's layout names it: ⌘V is the key
 * that types "v", which Dvorak has where QWERTY has "." (ADR-261).
 *
 * The physical key decides where the layout's own answer is no name for a
 * shortcut: Shift and Option change it (⌥B is "∫", ⇧/ is "?"), a Cyrillic or
 * Greek layout has no Latin letters, AZERTY types digits only with Shift, and
 * a dead key types nothing yet.
 */
export function eventKey(event: KeyPress): string | null {
  const key = (event.key ?? "").toLowerCase();
  if (/^[a-z]$/.test(key)) return key;
  const digit = /^Digit[0-9]$/.test(event.code ?? "");
  if (!digit && !event.shiftKey && !event.altKey && LAYOUT_PUNCTUATION.has(key)) return key;
  return physicalKey(event);
}

/** The key by its place on a US keyboard, whatever the layout types with it. */
export function physicalKey(event: KeyPress): string | null {
  if (MODIFIER_KEYS.has(event.key)) return null;
  const code = event.code ?? "";
  if (/^Key[A-Z]$/.test(code)) return code.slice(3).toLowerCase();
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^Numpad[0-9]$/.test(code)) return code.slice(6);
  if (/^F([1-9]|1[0-2])$/.test(code)) return code.toLowerCase();
  const mapped = CODE_KEYS[code];
  if (mapped) return mapped;
  const key = (event.key ?? "").toLowerCase();
  return key.length > 0 && key !== "unidentified" && key !== "dead" ? key : null;
}

/** Whether an Alt key that is no AltGr is down, by the keys pressed themselves. */
const alt = { down: false };

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  const note = (event: KeyboardEvent) => {
    // AltGr names itself; where a layout has none, the right key is an Alt too.
    if (event.key === "Alt") alt.down = event.type === "keydown";
    else if (event.key === "AltGraph" || !event.altKey) alt.down = false;
  };
  window.addEventListener("keydown", note, { capture: true, passive: true });
  window.addEventListener("keyup", note, { capture: true, passive: true });
  // Let go in another window: Alt+Tab.
  window.addEventListener("blur", () => {
    alt.down = false;
  });
}

/** What tells AltGr from the Ctrl and Alt it may be reported as. */
type AltGraphPress = { getModifierState?: (key: "AltGraph") => boolean };

/**
 * Whether AltGr is held, which types a character on many layouts and is never
 * part of a shortcut: Windows reports it as Ctrl+Alt. Firefox there answers the
 * same for the two keys themselves, so an Alt key seen going down decides. A
 * Mac has no AltGr, and Firefox answers for its Option key.
 */
export function isAltGraph(event: AltGraphPress, apple = isApplePlatform): boolean {
  return !apple && !alt.down && (event.getModifierState?.("AltGraph") ?? false);
}

export function chordFromEvent(
  event: Pick<KeyboardEvent, "code" | "key" | "metaKey" | "ctrlKey" | "shiftKey" | "altKey"> &
    AltGraphPress,
  keyOf: (event: KeyPress) => string | null = eventKey,
): Chord | null {
  if (isAltGraph(event)) return null;
  const key = keyOf(event);
  if (!key) return null;
  // Option/Alt alone is only meaningful for a command that opted in; no other
  // command binds such a chord, so matching stays unambiguous.
  if (!(event.metaKey || event.ctrlKey)) {
    if (!event.altKey) return null;
    return { mod: false, shift: event.shiftKey, alt: true, key };
  }
  return { mod: true, shift: event.shiftKey, alt: event.altKey, key };
}

export function formatChord(chord: Chord): string {
  return [
    chord.mod ? "mod" : null,
    chord.shift ? "shift" : null,
    chord.alt ? "alt" : null,
    chord.key,
  ]
    .filter(Boolean)
    .join("+");
}

export function parseChord(value: string): Chord | null {
  const parts = value.toLowerCase().split("+");
  // "mod++" binds the plus key.
  if (value.endsWith("++")) parts.splice(parts.length - 2, 2, "+");
  const key = parts.pop();
  if (!key) return null;
  const mods = new Set(parts);
  for (const mod of mods) if (mod !== "mod" && mod !== "shift" && mod !== "alt") return null;
  // A chord with no Cmd/Ctrl must still be an Option chord; `rebind` further
  // limits it to the one command that opted in.
  if (!mods.has("mod") && !mods.has("alt")) return null;
  return {
    mod: mods.has("mod"),
    shift: mods.has("shift"),
    alt: mods.has("alt"),
    key,
  };
}

// ---------------------------------------------------------------------------
// Overrides
// ---------------------------------------------------------------------------

const STORAGE_KEY = "rein.keybindings";

type Overrides = Partial<Record<CommandId, string>>;

/** The saved bindings this version knows: another tab may run a newer one. */
function known(saved: Record<string, unknown>): Overrides {
  const out: Overrides = {};
  for (const [id, binding] of Object.entries(saved)) {
    if (SPEC.has(id as CommandId) && typeof binding === "string" && parseChord(binding)) {
      out[id as CommandId] = binding;
    }
  }
  return out;
}

/** Chords chosen here that another command had by the time they could be stored, and that command. */
const dropped = new Map<CommandId, { binding: string; by: CommandId }>();
/** Commands reset in this window by a change that still waits to be stored. */
const resetHere = new Set<CommandId>();

/**
 * A chord chosen while storage did not take it was checked against the bindings of
 * then. Those stored by now decide: one that another command has runs that command,
 * never both, so the one chosen here goes back to what is stored for it. What another
 * command has is judged without the one chosen here, which would else take its default
 * from it: another window may have given that default back meanwhile. A command that
 * was reset here is another matter: the person saw it move to its next free chord.
 */
function withoutClashes(
  value: Record<string, unknown>,
  stored: Record<string, unknown>,
): Record<string, unknown> {
  let made = value;
  for (;;) {
    const now = known(made);
    const clash = COMMANDS.flatMap(({ id }) => {
      const binding = now[id];
      if (binding === undefined || made[id] === stored[id]) return [];
      const { [id]: _chosen, ...others } = now;
      const other = COMMANDS.find(
        (each) =>
          each.id !== id && bindingIn(resetHere.has(each.id) ? now : others, each.id) === binding,
      );
      return other ? [{ id, binding, by: other.id }] : [];
    })[0];
    if (!clash) return made;
    dropped.set(clash.id, { binding: clash.binding, by: clash.by });
    const { [clash.id]: _chosen, ...rest } = made;
    made = clash.id in stored ? { ...rest, [clash.id]: stored[clash.id] } : rest;
  }
}

let version = 0;
const listeners = new Set<() => void>();

// Saved bindings are kept current across tabs (`storedSetting`): a rebind
// starts from what is stored now, so another tab's rebinds stay. They are kept
// raw, those of a newer version included, so an entry this one cannot read goes
// back as it was.
let overrides: Overrides = {};
const storedOverrides = storedSetting<Record<string, unknown>>({
  key: STORAGE_KEY,
  parse: recordIn,
  validate: withoutClashes,
  onChange: () => {
    overrides = known(storedOverrides.get());
    version += 1;
    for (const listener of listeners) listener();
  },
});

overrides = known(storedOverrides.get());

/** Changes the saved bindings from the stored ones; a refused write still applies. */
function commit(change: (latest: Record<string, unknown>) => Record<string, unknown>): void {
  storedOverrides.update(change);
}

/**
 * Gives `id` a binding of its own, or takes it back with `null`. Made late, because
 * storage refused it, it does not undo what another window chose for `id` since.
 */
function commitOwn(id: CommandId, binding: string | null): void {
  storedOverrides.sync();
  const seen = storedOverrides.get()[id];
  // Nothing waits, so what was reset before is stored: from here on it is as any other.
  if (storedOverrides.isStored()) resetHere.clear();
  if (binding === null) resetHere.add(id);
  else resetHere.delete(id);
  dropped.delete(id);
  commit((latest) => {
    if (latest[id] !== seen) return latest;
    const { [id]: _own, ...rest } = latest;
    return binding === null ? rest : { ...rest, [id]: binding };
  });
}

/** Reads the saved bindings again (tests). */
export function reloadKeybindings(): void {
  storedOverrides.reload();
}

/**
 * The desktop's window capture shortcut while capture is on (ADR-154). A
 * global shortcut takes its keys before rein's window sees them, so no
 * command may be bound to it: a rebind onto it is refused, and Reset moves
 * a command whose default it is to its next fallback.
 */
let globalChord: string | null = null;

/** Sets (or clears) the chord the window capture shortcut holds. */
export function setGlobalShortcut(binding: string | null): void {
  const chord = binding ? parseChord(binding) : null;
  const next = chord ? formatChord(chord) : null;
  if (next === globalChord) return;
  globalChord = next;
  version += 1;
  for (const listener of listeners) listener();
}

/** The chord the window capture shortcut holds, or null. */
export function globalShortcut(): string | null {
  return globalChord;
}

/**
 * The command `binding` would run if window capture reserved nothing: one
 * whose saved binding it is, or whose default (or first free fallback) it is.
 * For checking keys a desktop chose before rein reserves them, so the answer
 * never depends on what is reserved already.
 */
export function commandClaiming(binding: string): CommandId | null {
  const chord = parseChord(binding);
  if (!chord) return null;
  const wanted = formatChord(chord);
  for (const command of COMMANDS) {
    const spec = commandSpec(command.id);
    const own =
      overrides[command.id] ??
      [defaultBinding(spec), ...(spec.fallbacks ?? [])].find(
        (candidate) => !savedOnOther(overrides, candidate, command.id),
      );
    if (own === wanted) return command.id;
  }
  return null;
}

/** The other command whose saved binding is `binding`, if any. */
function savedOnOther(saves: Overrides, binding: string, id: CommandId): CommandId | null {
  for (const [other, saved] of Object.entries(saves)) {
    if (other !== id && saved === binding) return other as CommandId;
  }
  return null;
}

/**
 * The chord that runs `id` now, or `""` when it has none.
 *
 * The command's own saved binding comes first. Otherwise its default, unless
 * a binding saved on another command already uses it (saved before that
 * default existed): a saved binding wins, so the default moves to the
 * command's next free fallback, or is given up when it has none left.
 * Every display and match goes through here, so an unbound command shows no
 * shortcut and never matches.
 */
export function bindingFor(id: CommandId): string {
  return bindingIn(overrides, id);
}

function bindingIn(saves: Overrides, id: CommandId): string {
  return saves[id] ?? resetIn(saves, id);
}

/**
 * The chord `id` would have without its own saved binding: its default, or
 * the first free fallback, or `""`. What Settings' Reset would give it.
 */
export function bindingAfterReset(id: CommandId): string {
  return resetIn(overrides, id);
}

function resetIn(saves: Overrides, id: CommandId): string {
  const spec = commandSpec(id);
  for (const candidate of [defaultBinding(spec), ...(spec.fallbacks ?? [])]) {
    if (!savedOnOther(saves, candidate, id) && candidate !== globalChord) return candidate;
  }
  return "";
}

/** What holds a command's default: another command, or window capture. */
export type DefaultHolder = CommandId | "windowCapture";

/**
 * The chord `id` does not run though it is its default, or was chosen for it, and what
 * holds that chord: a binding saved on another command, or the window capture shortcut.
 */
export function chordTakenFrom(id: CommandId): { binding: string; by: DefaultHolder } | null {
  const lost = dropped.get(id);
  if (lost && bindingFor(lost.by) === lost.binding) return lost;
  const own = overrides[id];
  if (own !== undefined) {
    const other = commandForBinding(own, id);
    return other ? { binding: own, by: other } : null;
  }
  const binding = defaultBinding(commandSpec(id));
  const by = savedOnOther(overrides, binding, id);
  if (by) return { binding, by };
  return binding === globalChord ? { binding, by: "windowCapture" } : null;
}

export function isCustomized(id: CommandId): boolean {
  return overrides[id] !== undefined && overrides[id] !== defaultBinding(commandSpec(id));
}

/** The command a chord already runs, other than `except`. */
export function commandForBinding(binding: string, except?: CommandId): CommandId | null {
  for (const command of COMMANDS) {
    if (command.id !== except && bindingFor(command.id) === binding) return command.id;
  }
  return null;
}

/**
 * The command a chord runs. None while two have it, which only bindings stored by two
 * windows at one moment can bring about: one of them may be Approve.
 */
export function commandRunBy(binding: string): CommandId | null {
  const command = commandForBinding(binding);
  return command && commandForBinding(binding, command) === null ? command : null;
}

export type ApplyRebindResult =
  | { ok: true }
  | { ok: false; code: "needsModifier" | "browserReserved" | "windowCapture" }
  | { ok: false; code: "alreadyUsed"; taken: CommandId };

export function applyRebind(id: CommandId, binding: string): ApplyRebindResult {
  // Another tab may have saved a binding since: check against it.
  storedOverrides.sync();
  const chord = parseChord(binding);
  if (!chord) return { ok: false, code: "needsModifier" };
  if (!chord.mod && !commandSpec(id).allowBareAlt) {
    return { ok: false, code: "needsModifier" };
  }
  if (!chord.mod && !chord.alt) {
    return { ok: false, code: "needsModifier" };
  }
  const normalized = formatChord(chord);
  if (isHostedWeb() && BROWSER_DENIED.has(normalized)) {
    return { ok: false, code: "browserReserved" };
  }
  if (normalized === globalChord) return { ok: false, code: "windowCapture" };
  const taken = commandForBinding(normalized, id);
  if (taken) {
    return { ok: false, code: "alreadyUsed", taken };
  }
  commitOwn(id, normalized === defaultBinding(commandSpec(id)) ? null : normalized);
  return { ok: true };
}

export function resetBinding(id: CommandId): void {
  commitOwn(id, null);
}

export function resetAllBindings(): void {
  dropped.clear();
  resetHere.clear();
  storedOverrides.sync();
  // Only what was there at the press: another window can choose one before this is stored.
  const seen = storedOverrides.get();
  commit((latest) =>
    Object.fromEntries(Object.entries(latest).filter(([id, own]) => own !== seen[id])),
  );
}

export function matchCommand(chord: Chord): CommandId | null {
  return commandRunBy(formatChord(chord));
}

/** Re-renders when any binding changes. */
export function useKeybindingsVersion(): number {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => version,
    () => 0,
  );
}

// ---------------------------------------------------------------------------
// Display
// ---------------------------------------------------------------------------

export const isApplePlatform =
  typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);

const KEY_DISPLAY: Record<string, string> = {
  enter: "↵",
  backspace: "⌫",
  delete: "Del",
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
  space: "Space",
  tab: "Tab",
  escape: "Esc",
};

/** A single character or a function key (`f6`) in capitals; other names as is. */
function capKey(key: string): string {
  return key.length === 1 || /^f([1-9]|1[0-2])$/.test(key) ? key.toUpperCase() : key;
}

/** Keycap labels, one per key: `["⌘", "⇧", "N"]` or `["Ctrl", "Shift", "N"]`. */
export function chordKeys(binding: string, apple = isApplePlatform): string[] {
  const chord = parseChord(binding);
  if (!chord) return [];
  const keys = [];
  if (chord.mod) keys.push(apple ? "⌘" : "Ctrl");
  if (chord.alt) keys.push(apple ? "⌥" : "Alt");
  if (chord.shift) keys.push(apple ? "⇧" : "Shift");
  keys.push(KEY_DISPLAY[chord.key] ?? capKey(chord.key));
  return keys;
}

/** Plain text for titles and tooltips: "Ctrl+Shift+N" or "⌘⇧N". */
export function chordText(binding: string, apple = isApplePlatform): string {
  const keys = chordKeys(binding, apple);
  return apple ? keys.join("") : keys.join("+");
}

const ARIA_KEYS: Record<string, string> = {
  enter: "Enter",
  backspace: "Backspace",
  delete: "Delete",
  arrowup: "ArrowUp",
  arrowdown: "ArrowDown",
  arrowleft: "ArrowLeft",
  arrowright: "ArrowRight",
  space: "Space",
  tab: "Tab",
  escape: "Escape",
};

/** The `aria-keyshortcuts` value for a binding: "Control+Alt+P" or "Meta+Alt+P". */
export function ariaKeyShortcut(binding: string, apple = isApplePlatform): string | undefined {
  const chord = parseChord(binding);
  if (!chord) return undefined;
  return [
    chord.mod ? (apple ? "Meta" : "Control") : null,
    chord.alt ? "Alt" : null,
    chord.shift ? "Shift" : null,
    ARIA_KEYS[chord.key] ?? capKey(chord.key),
  ]
    .filter(Boolean)
    .join("+");
}

export function shortcutText(id: CommandId): string {
  return chordText(bindingFor(id));
}

/** "New thread  Ctrl+Shift+N" for a button title. */
export function titleWithShortcut(label: string, id: CommandId): string {
  return `${label}  ${shortcutText(id)}`;
}

/**
 * `titleWithShortcut` for a render. It reads the bindings on every render and
 * redraws when one is rebound, so a component the React Compiler memoises
 * (ADR-215) never keeps a stale shortcut in its title.
 */
export function useShortcutTitle(label: string, id: CommandId): string {
  useKeybindingsVersion();
  return titleWithShortcut(label, id);
}
