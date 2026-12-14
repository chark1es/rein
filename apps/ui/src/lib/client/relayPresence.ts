/**
 * Presence pushes from rein-connect, handed from the secure transport's relay
 * socket to whoever keeps the machine list (ADR-092).
 *
 * The relay broadcasts `{ type: "presence", presence }` to every device of the
 * account whenever a daemon connects or drops. The transport only forwards
 * them here, so it stays free of store imports; the remote store applies them
 * to its machine rows at once instead of waiting for its next poll.
 */
export type RelayPresence = {
  machineId: string;
  online: boolean;
  /** When rein-connect last saw the daemon (ms), if it says. */
  lastSeenAt: number | null;
  /** When the daemon's current relay link came up (ms), if it says. */
  onlineSince: number | null;
};

type Listener = (presence: RelayPresence) => void;

const listeners = new Set<Listener>();

export function onRelayPresence(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function time(value: unknown): number | null {
  if (typeof value !== "string" || value === "") return null;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? ms : null;
}

/**
 * Reads one relay `presence` payload and tells the listeners. Anything that
 * does not name a machine and its state is ignored: the payload comes from
 * the network, not from this app.
 */
export function emitRelayPresence(payload: unknown): void {
  if (typeof payload !== "object" || payload === null) return;
  const raw = payload as Record<string, unknown>;
  if (typeof raw.machine_id !== "string" || typeof raw.online !== "boolean") return;
  const presence: RelayPresence = {
    machineId: raw.machine_id,
    online: raw.online,
    // `last_seen_at` is the newer relay's name for it (ADR-089); an older
    // relay sends `last_seen`.
    lastSeenAt: time(raw.last_seen_at) ?? time(raw.last_seen),
    onlineSince: time(raw.online_since),
  };
  for (const listener of [...listeners]) listener(presence);
}

/**
 * A computer of the account was renamed (ADR-141): rein-connect pushes
 * `{ type: "machine_renamed", renamed }` to every device of the account, so
 * its name changes on screen without waiting for the next machine read.
 */
export type RelayMachineRenamed = { machineId: string; name: string };

type RenameListener = (renamed: RelayMachineRenamed) => void;

const renameListeners = new Set<RenameListener>();

export function onRelayMachineRenamed(listener: RenameListener): () => void {
  renameListeners.add(listener);
  return () => renameListeners.delete(listener);
}

/** Reads one relay `machine_renamed` payload; anything malformed is ignored. */
export function emitRelayMachineRenamed(payload: unknown): void {
  if (typeof payload !== "object" || payload === null) return;
  const raw = payload as Record<string, unknown>;
  if (typeof raw.machine_id !== "string" || typeof raw.name !== "string") return;
  if (raw.name.trim() === "") return;
  const renamed = { machineId: raw.machine_id, name: raw.name };
  for (const listener of [...renameListeners]) listener(renamed);
}
