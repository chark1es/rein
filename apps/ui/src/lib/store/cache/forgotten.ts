/**
 * Told whenever this device forgets saved threads: the account was left, or a
 * computer removed or replaced. What holds a person's words in memory beside
 * them registers here once it is loaded, so startup loads none of it.
 */
const listeners = new Set<() => void>();

export function onThreadsForgotten(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function tellThreadsForgotten(): void {
  for (const listener of [...listeners]) listener();
}
