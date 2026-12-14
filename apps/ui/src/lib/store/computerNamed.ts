/**
 * "A connected computer said its name" (ADR-141), from its `hello` and live
 * from `hosts_changed`. The app store tells it; the remote store listens, so
 * Connect's machine list follows at once. Kept apart from both stores so
 * neither has to import the other for it.
 */
import type { MachineKey } from "./machines";

type ComputerNamedListener = (key: MachineKey, name: string) => void;

const listeners = new Set<ComputerNamedListener>();

/** Tells `listener` each name a connected computer says it has. */
export function onComputerNamed(listener: ComputerNamedListener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Tells every listener that the computer under `key` is called `name`. */
export function tellComputerNamed(key: MachineKey, name: string): void {
  for (const listener of [...listeners]) listener(key, name);
}
