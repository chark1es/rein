/**
 * What the new-thread chooser decided, said explicitly (ADR-154).
 *
 * A window capture that found no draft opens the chooser and waits for the
 * draft the person picks. It must not guess that from the store (the
 * chooser closes and Add project opens in two separate updates, and other
 * devices change presets), so the chooser and Add project say what happened:
 *
 * - `picked`: a project or chat was chosen; `selection` is the draft's
 *   preset object it opened;
 * - `adding`: "Add project…" was chosen; the outcome comes when the Add
 *   project opening that follows closes, as `added`;
 * - `addOpened`: Add project opened, as its `opening`th opening. A capture
 *   waiting through "Add project…" belongs to the first opening after
 *   `adding`; any later opening means that one is over;
 * - `added`: Add project's `opening` closed; `selection` is the draft it
 *   continued into, or null when it continued into none (closed without a
 *   project, "Continue in background", or the computer went away);
 * - `dismissed`: the chooser closed without a choice (Escape, a click
 *   outside, a draft another screen opened over it, or a pick that could
 *   not open).
 *
 * Each opening of the chooser reports one decision (`picked`, `adding` or
 * `dismissed`); the first wins, so the close that follows a pick does not
 * also count as a dismissal.
 */

export type ChooserOutcome =
  | { kind: "picked"; selection: object }
  | { kind: "adding" }
  | { kind: "addOpened"; opening: number }
  | { kind: "added"; opening: number; selection: object | null }
  | { kind: "dismissed" };

const listeners = new Set<(outcome: ChooserOutcome) => void>();
let decided = true;

function tell(outcome: ChooserOutcome): void {
  for (const listener of [...listeners]) listener(outcome);
}

/** The chooser opened: the next decision is this opening's. */
export function chooserOpened(): void {
  decided = false;
}

/** The chooser's decision for this opening; later ones are ignored. */
export function reportChooser(
  outcome: Exclude<ChooserOutcome, { kind: "added" } | { kind: "addOpened" }>,
): void {
  if (decided) return;
  decided = true;
  tell(outcome);
}

let picking = false;

/**
 * Runs one of the chooser's own picks: the draft it opens (which closes the
 * chooser) is the pick it then reports, not a dismissal.
 */
export function whilePicking<T>(pick: () => T): T {
  picking = true;
  try {
    return pick();
  } finally {
    picking = false;
  }
}

/**
 * A draft opened over the chooser and closed it (`openNewThread`). Unless
 * the chooser itself picked it (`whilePicking`), the chooser closed without
 * a choice: a draft another screen opened is never the pick.
 */
export function chooserClosedByDraft(): void {
  if (!picking) reportChooser({ kind: "dismissed" });
}

/** Add project opened as its `opening`th opening (`openAddProject`). */
export function reportAddOpened(opening: number): void {
  tell({ kind: "addOpened", opening });
}

/** Add project's `opening` closed (`closeAddProject`), into `selection` or none. */
export function reportAdded(opening: number, selection: object | null): void {
  tell({ kind: "added", opening, selection });
}

/** Listens to every outcome; returns the way to stop. */
export function onChooserOutcome(listener: (outcome: ChooserOutcome) => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
