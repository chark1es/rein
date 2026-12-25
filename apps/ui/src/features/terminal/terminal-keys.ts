/**
 * What a key does in the terminal instead of going to the program, by the
 * platform's own rules, and the phone's Ctrl key.
 */

export type TerminalPlatform = "apple" | "windows" | "other";

export function terminalPlatform(): TerminalPlatform {
  const platform = typeof navigator === "undefined" ? "" : navigator.platform;
  if (/Mac|iPhone|iPad/.test(platform)) return "apple";
  return /^Win/.test(platform) ? "windows" : "other";
}

/**
 * - `copy`: copy the selection and keep it.
 * - `copyOnce`: copy the selection and clear it, so the same key interrupts
 *   the program the next time.
 * - `paste`: leave the key to the browser, whose paste event xterm handles.
 * - `find`: open the terminal's own find.
 */
export type TerminalKeyAction = "copy" | "copyOnce" | "paste" | "find";

type Key = Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey">;

/** The Latin letter of a key, also under a layout that types another script. */
function letter(event: Key): string {
  const key = event.key.toLowerCase();
  if (/^[a-z]$/.test(key)) return key;
  return key > "\u007f" && /^Key[A-Z]$/.test(event.code) ? event.code.slice(3).toLowerCase() : "";
}

/**
 * macOS uses only Cmd, so Ctrl+C and Ctrl+V are always the shell's. Elsewhere
 * Ctrl+C copies while text is selected and Ctrl+Shift+C always copies; Windows
 * pastes on Ctrl+V, as its terminals do, while Linux leaves it to the shell
 * and pastes on Ctrl+Shift+V. A chord with Alt is always the program's.
 */
export function terminalKeyAction(
  event: Key,
  platform: TerminalPlatform,
  hasSelection: boolean,
): TerminalKeyAction | null {
  const apple = platform === "apple";
  const main = apple ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
  if (!main || event.altKey) return null;
  switch (letter(event)) {
    case "c":
      if (!apple && event.shiftKey) return "copy";
      if (!hasSelection || event.shiftKey) return null;
      return apple ? "copy" : "copyOnce";
    case "v":
      return apple || event.shiftKey || platform === "windows" ? "paste" : null;
    case "f":
      return event.shiftKey === !apple ? "find" : null;
    default:
      return null;
  }
}

/** The keys that open the terminal's find, for `Tip` and `aria-keyshortcuts`. */
export const TERMINAL_FIND_KEYS = { apple: "mod+f", other: "mod+shift+f" } as const;

const CONTROL: Record<string, string> = {
  "@": "\u0000",
  " ": "\u0000",
  "2": "\u0000",
  "[": "\u001b",
  "3": "\u001b",
  "\\": "\u001c",
  "4": "\u001c",
  "]": "\u001d",
  "5": "\u001d",
  "^": "\u001e",
  "6": "\u001e",
  _: "\u001f",
  "/": "\u001f",
  "7": "\u001f",
  "?": "\u007f",
  "8": "\u007f",
};

/** What Ctrl and `character` send, or `null` when there is no such code. */
export function controlCode(character: string): string | null {
  if (/^[a-z]$/i.test(character)) return String.fromCharCode(character.charCodeAt(0) & 0x1f);
  return CONTROL[character] ?? null;
}
