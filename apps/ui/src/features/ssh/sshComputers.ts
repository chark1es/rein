/**
 * The computers this desktop added over SSH (ADR-142), as the connection
 * layer and Settings read them.
 *
 * The desktop shell owns the list and each computer's port forward; this
 * module mirrors it, follows the forwards' changes, and keeps the one-time
 * pairing secret of a computer whose first handshake has not happened yet.
 * Small on purpose: `machineSync` loads it at start to keep each one
 * connected.
 */
import { useSyncExternalStore } from "react";

import { ensureNamedIdentity, forgetNamedIdentity } from "@/lib/client/secure";
import { deleteSecret, getSecret, setSecret } from "@/lib/platform/secrets";
import { type SshComputer, type SshForwardState, sshShell } from "@/lib/platform/sshShell";

type State = { loaded: boolean; computers: readonly SshComputer[] };

let state: State = { loaded: false, computers: [] };
const listeners = new Set<() => void>();

function set(next: State): void {
  state = next;
  for (const listener of [...listeners]) listener();
}

/** Every computer added over SSH, as last read from the shell. */
export function sshComputers(): readonly SshComputer[] {
  return state.computers;
}

/** One of them, by the shell's id. */
export function sshComputer(id: string): SshComputer | undefined {
  return state.computers.find((computer) => computer.id === id);
}

export function onSshComputersChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The list, re-rendering when it or a forward changes. */
export function useSshComputers(): State {
  return useSyncExternalStore(onSshComputersChange, () => state);
}

function patch(id: string, change: Partial<SshComputer>): void {
  const index = state.computers.findIndex((computer) => computer.id === id);
  if (index < 0) return;
  const current = state.computers[index] as SshComputer;
  const next = { ...current, ...change };
  if (next.port === current.port && sameForward(next.forward, current.forward)) return;
  const computers = [...state.computers];
  computers[index] = next;
  set({ ...state, computers });
}

function sameForward(a: SshForwardState, b: SshForwardState): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** A computer the add flow just added. */
export function noteSshComputerAdded(computer: SshComputer): void {
  const others = state.computers.filter((known) => known.id !== computer.id);
  set({ loaded: true, computers: [...others, computer] });
}

/** A computer removed here. */
export function noteSshComputerRemoved(id: string): void {
  set({ ...state, computers: state.computers.filter((computer) => computer.id !== id) });
}

let started = false;

/** Reads the list once and follows the forwards. The desktop only. */
export function startSshComputers(): void {
  if (started) return;
  const shell = sshShell();
  if (!shell) return;
  started = true;
  void shell.onForward((change) =>
    patch(change.id, { port: change.port, forward: change.forward }),
  );
  void shell.computers().then(
    (computers) => set({ loaded: true, computers }),
    () => set({ ...state, loaded: true }),
  );
}

/** Test hook. */
export function resetSshComputersForTests(computers: readonly SshComputer[] = []): void {
  started = false;
  set({ loaded: true, computers });
}

// ---------------------------------------------------------------------------
// The first pairing's one-time secret
// ---------------------------------------------------------------------------

const PENDING_PREFIX = "rein.ssh.pending.";

/**
 * Keeps the one-time secret a computer's first handshake presents. It is
 * spent by that handshake (`forgetPendingPairing`); the computer's own
 * pairing lasts two minutes, so a secret left behind is useless after that.
 */
export async function savePendingPairing(id: string, psk: string): Promise<void> {
  await setSecret(`${PENDING_PREFIX}${id}`, psk);
}

/** The secret still waiting for `id`'s first handshake, if any. */
export async function pendingPairing(id: string): Promise<string | null> {
  try {
    return await getSecret(`${PENDING_PREFIX}${id}`);
  } catch {
    return null;
  }
}

/** Forgets it: the handshake spent it, or the computer is gone. */
export function forgetPendingPairing(id: string): void {
  void deleteSecret(`${PENDING_PREFIX}${id}`).catch(() => undefined);
}

// ---------------------------------------------------------------------------
// This device's identity on each computer
// ---------------------------------------------------------------------------

const IDENTITY_PREFIX = "rein.ssh.identity.";

/** Where `id`'s device identity is kept. */
export function sshIdentityKey(id: string): string {
  return `${IDENTITY_PREFIX}${id}`;
}

/**
 * The device identity `id` knows this desktop by: one per computer added over
 * SSH, never the device's own, so removing one revokes only that key and
 * leaves every other pairing (another alias of the same computer included)
 * alone. Made on its first handshake.
 */
export function sshIdentity(id: string): Promise<string> {
  return ensureNamedIdentity(sshIdentityKey(id));
}

/**
 * Forgets `id`'s identity: the computer was removed, or is paired again
 * after its key was revoked there. The next handshake makes a fresh one,
 * which the computer has never revoked.
 */
export function forgetSshIdentity(id: string): Promise<void> {
  return forgetNamedIdentity(sshIdentityKey(id));
}
