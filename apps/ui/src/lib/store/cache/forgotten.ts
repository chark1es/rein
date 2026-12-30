/**
 * Told whenever this device forgets saved threads: the account was left, or a
 * computer removed or replaced. What holds a person's words in memory beside
 * them registers here once it is loaded, so startup loads none of it.
 *
 * Not told of a computer that refuses this device: that only hides (ADR-297).
 */

/** Says of each target (`keptDataTarget`) whether it is forgotten. */
type Gone = (target: string) => boolean;

const listeners = new Set<(gone: Gone) => void>();

export function onThreadsForgotten(listener: (gone: Gone) => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function tellThreadsForgotten(gone: Gone): void {
  for (const listener of [...listeners]) listener(gone);
}
