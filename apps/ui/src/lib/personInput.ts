/**
 * How much the person has done on this page, for a result that arrives late
 * and wants to move them: a message box keeps the focus from one thread to the
 * next, so a move in the middle of a sentence puts the rest of it, and the
 * Enter, in another thread.
 *
 * Counts, not times: two that are equal mean nothing was done in between. The
 * listeners are here before any of the app's own, so the press that starts an
 * action is always counted before the action reads them.
 */
let presses = 0;
let typed = 0;

if (typeof window !== "undefined") {
  const quiet = { capture: true, passive: true } as const;
  const press = () => {
    presses += 1;
  };
  window.addEventListener("pointerdown", press, quiet);
  // Reading on is doing something too. A finger that scrolls went down first.
  window.addEventListener("wheel", press, quiet);
  // The repeats of a held shortcut are still the press that ran it.
  window.addEventListener("keydown", (event) => event.repeat || press(), quiet);
  // Dictation and a paste from a menu type without a key.
  window.addEventListener(
    "input",
    () => {
      press();
      typed += 1;
    },
    quiet,
  );
}

/** Every key, pointer press, turn of the wheel and edit so far. */
export function pressCount(): number {
  return presses;
}

/** Every edit of a field so far. The Enter that sends is none. */
export function typedCount(): number {
  return typed;
}
