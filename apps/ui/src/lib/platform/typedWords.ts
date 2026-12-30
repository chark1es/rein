/**
 * Whether words somebody typed are only on this page, so that nothing loads the
 * page again by itself while they are (ADR-317).
 *
 * Most forms keep what is typed in their own state until it is saved, and there
 * are too many to ask each. So a field counts from its first key for as long as
 * it is on the page with something in it. One whose words are kept elsewhere
 * says so with `data-kept-words`, on itself or around it.
 */
import { composing } from "./otaSafeApply";

const KEPT = "[data-kept-words], .terminal-surface";

const typed = new Set<Element>();

function note(event: Event): void {
  const field = event.composedPath()[0];
  if (!(field instanceof Element) || field.closest(KEPT)) return;
  for (const each of typed) if (!each.isConnected) typed.delete(each);
  typed.add(field);
}

/** Follows what is typed on the page; returns the way to stop. */
export function watchTypedWords(
  host: Pick<Window, "addEventListener" | "removeEventListener">,
): () => void {
  host.addEventListener("input", note, true);
  return () => host.removeEventListener("input", note, true);
}

export function holdsTypedWords(): boolean {
  return [...typed].some((field) => field.isConnected && composing(field));
}
