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

import { base64UrlToHex } from "@/features/remote/connect";
import type { ClientRequest, ResponseBody } from "@/gen";
import { identity_public } from "@/gen/transport-wasm/rein_transport_wasm";
import { ensureNamedIdentity, forgetNamedIdentity, keptNamedIdentity } from "@/lib/client/secure";
import { loadTransportWasm } from "@/lib/client/wasm";
import { deleteSecret, getSecret, setSecret } from "@/lib/platform/secrets";
import {
  isSshFailure,
  type SshComputer,
  type SshFailure,
  type SshForwardState,
  type SshShell,
  sshShell,
  syncSshForwards,
} from "@/lib/platform/sshShell";

/**
 * The connection errors that mean the computer refused this device's key or
 * pairing secret for good: retrying cannot fix them, pairing again can.
 */
export const SSH_REFUSED_CODES: ReadonlySet<string> = new Set([
  "unauthorized",
  "forbidden",
  "unsupported",
]);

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

/**
 * Starts the shell's forwards (or, in demo mode, stops them), then reads the
 * list once and follows the forwards. The desktop only.
 */
export function startSshComputers(): void {
  syncSshForwards();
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
// This device's identity on each computer, and every key it may trust
// ---------------------------------------------------------------------------

const IDENTITY_PREFIX = "rein.ssh.identity.";

/** Where `id`'s device identity is kept. */
export function sshIdentityKey(id: string): string {
  return `${IDENTITY_PREFIX}${id}`;
}

/** The public key (hex) a device identity is known by: what a revoke names. */
export async function publicKeyOf(identity: string): Promise<string> {
  await loadTransportWasm();
  const own = JSON.parse(identity_public(identity)) as { noisePublic: string };
  return base64UrlToHex(own.noisePublic);
}

/**
 * Why an SSH step stopped before it changed anything: the keys this desktop
 * keeps for a computer could not be read (a locked or refused keychain, a
 * ledger that does not parse). Trying again may work; nothing was revoked,
 * forgotten or replaced.
 */
export function keysUnreadable(error: unknown): SshFailure {
  if (isSshFailure(error)) return error;
  return {
    kind: "keys_unreadable",
    detail: error instanceof Error ? error.message : String(error),
  };
}

function ledger(): SshShell {
  const shell = sshShell();
  if (!shell) throw { kind: "other", detail: "no desktop shell" } satisfies SshFailure;
  return shell;
}

/**
 * The device identity `id` knows this desktop by: one per computer added over
 * SSH, never the device's own, so removing one revokes only that key and
 * leaves every other pairing (another alias of the same computer included)
 * alone. Made on its first handshake.
 *
 * A new one is written to the shell's key ledger (ADR-142) before it is kept,
 * so before the pairing that uses it leaves this desktop: a key the computer
 * may trust is never one this desktop forgot. A ledger that cannot be written
 * fails the dial; a kept identity that cannot be read fails it too, rather
 * than making a new one.
 */
export function sshIdentity(id: string): Promise<string> {
  return ensureNamedIdentity(sshIdentityKey(id), async (identity) => {
    await ledger().recordKey(id, await publicKeyOf(identity));
  });
}

/**
 * Forgets `id`'s identity: the computer was removed, or is paired again
 * after its key was revoked there. The next handshake makes a fresh one,
 * which the computer has never revoked. Its public key stays on the ledger
 * until the computer confirms the revoke.
 */
export function forgetSshIdentity(id: string): Promise<void> {
  return forgetNamedIdentity(sshIdentityKey(id));
}

/**
 * `id`'s identity as kept now, or null when none was ever kept; never makes
 * one. Throws when the keychain cannot answer (locked, refused): that is not
 * "never paired", and nothing may be revoked or dropped on it.
 */
export function keptSshIdentity(id: string): Promise<string | null> {
  return keptNamedIdentity(sshIdentityKey(id));
}

/** Puts back an identity a Pair again that did not finish had set aside. */
export function restoreSshIdentity(id: string, identity: string): Promise<void> {
  return setSecret(sshIdentityKey(id), identity);
}

/**
 * The keys to revoke on `id`, in order: every key on the ledger for it,
 * this device's current one last (revoking it ends the session the revokes
 * go over). Throws when the ledger or the keychain cannot be read.
 */
export async function sshKeysToRevoke(id: string): Promise<{
  keys: string[];
  current: string | null;
}> {
  const own = await keptSshIdentity(id);
  const current = own === null ? null : await publicKeyOf(own);
  const listed = (await ledger().keys(id)).map((key) => key.toLowerCase());
  const others = listed.filter((key) => key !== current);
  return {
    keys: current !== null && listed.includes(current) ? [...others, current] : others,
    current,
  };
}

/** What revokes a key: a connected client of that computer. */
export type SshRevoker = {
  request(body: ClientRequest): Promise<ResponseBody>;
};

function alreadyGone(error: unknown): boolean {
  const proto = (error as { proto?: { code?: unknown } } | null)?.proto;
  return proto?.code === "not_found";
}

/**
 * Revokes `keys` on computer `id`, in order, over `client` (null when it is
 * not connected), and drops each one the computer confirmed from the ledger:
 * its answer, or its "no device paired with that key". True when every key is
 * confirmed gone. A key whose confirmation could not be written down stays
 * on the ledger, and its next revoke is answered "not found".
 */
export async function revokeSshKeys(
  id: string,
  keys: readonly string[],
  client: SshRevoker | null,
): Promise<boolean> {
  let all = true;
  for (const key of keys) {
    if (!client) {
      all = false;
      continue;
    }
    try {
      await client.request({ type: "revoke_direct_device", key });
    } catch (error) {
      if (!alreadyGone(error)) {
        all = false;
        continue;
      }
    }
    try {
      await ledger().keyRevoked(id, key);
    } catch {
      all = false;
    }
  }
  return all;
}

const retiredRevokes = new Map<string, Promise<boolean>>();
const pairingAgain = new Set<string>();

/** While Pair again runs for `id`, no key of it counts as retired. */
export function holdRetiredRevokes(id: string): () => void {
  pairingAgain.add(id);
  return () => pairingAgain.delete(id);
}

/**
 * Revokes every key on the ledger for `id` but the one this device uses now,
 * over `client`, that key's session; true once none is left. Called after a
 * new key said hello (Pair again, or an Add tried again after an attempt the
 * computer may have accepted), and on every later connect until it worked.
 * Does nothing while the keys cannot be read, or Pair again is choosing the
 * key in use.
 */
export function revokeRetiredSshKeys(id: string, client: SshRevoker): Promise<boolean> {
  const running = retiredRevokes.get(id);
  if (running) return running;
  const run = (async () => {
    try {
      if (pairingAgain.has(id)) return false;
      const { keys, current } = await sshKeysToRevoke(id);
      // Never the key this session runs on.
      if (current === null) return false;
      const retired = keys.filter((key) => key !== current);
      return retired.length === 0 ? true : await revokeSshKeys(id, retired, client);
    } finally {
      retiredRevokes.delete(id);
    }
  })();
  retiredRevokes.set(id, run);
  return run;
}
