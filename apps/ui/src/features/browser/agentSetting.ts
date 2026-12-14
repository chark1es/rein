/**
 * Labs → Agent browser access changed in this app (ADR-148). A tiny module
 * of its own, so the Labs page can say so without loading the browser.
 */

const listeners = new Set<() => void>();

export function onAgentSettingChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function agentSettingChanged(): void {
  for (const listener of [...listeners]) listener();
}
