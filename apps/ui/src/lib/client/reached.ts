/** What a daemon says of itself in its hello, to tell computers apart. */
export type ReachedComputer = {
  /** The rein-connect machine it owns; null while it is signed out. */
  readonly machineId: string | null;
  /** Its journal; null from an older daemon. */
  readonly journalId: string | null;
  /** The id it makes from its host's name. */
  readonly hostId: string | null;
};

/**
 * Whether two hellos can be of one computer: the one rule for it (ADR-321). A daemon
 * that was started again, updated or signed in stays the same one. Another machine is
 * another computer, and so is another journal, also at the same machine: nothing that
 * was asked of the old one exists in it. The host's name can change, so it counts only
 * where one of the two names no journal.
 *
 * A copied disk has the same journal. With no machine to tell it by, nothing here can;
 * whether it still knows what it was sent is asked of its journal (`ReinClient.request`).
 */
export function isSameComputer(one: ReachedComputer, other: ReachedComputer): boolean {
  const { machineId, journalId, hostId } = one;
  if (machineId && other.machineId && machineId !== other.machineId) return false;
  if (journalId && other.journalId) return journalId === other.journalId;
  if (machineId && other.machineId) return true;
  return !hostId || !other.hostId || hostId === other.hostId;
}
