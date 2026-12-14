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

import type { ClientRequest, ResponseBody } from "@/gen";
import { ensureNamedIdentity, forgetNamedIdentity } from "@/lib/client/secure";
import { deleteSecret, getSecret, setSecret } from "@/lib/platform/secrets";
import { type SshComputer, type SshForwardState, sshShell } from "@/lib/platform/sshShell";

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

/** `id`'s identity as kept now, or null when there is none; never makes one. */
export async function keptSshIdentity(id: string): Promise<string | null> {
  try {
    return await getSecret(sshIdentityKey(id));
  } catch {
    return null;
  }
}

/** Puts back an identity a Pair again that did not finish had set aside. */
export function restoreSshIdentity(id: string, identity: string): Promise<void> {
  return setSecret(sshIdentityKey(id), identity);
}

// ---------------------------------------------------------------------------
// Every key this desktop paired with a computer
// ---------------------------------------------------------------------------

const KEYS_PREFIX = "rein.ssh.keys.";

/**
 * The public keys (hex) this desktop paired with a computer and no longer
 * uses, kept while the computer stays listed (ADR-142). `retired` keys still
 * need a revoke there; `revoked` ones the computer confirmed are gone. So a
 * key Pair again replaced is revoked once the new one works, on the next
 * connect if that did not happen, and by Remove at the latest; and a Remove
 * tried again after its first attempt revoked everything says so.
 */
export type SshKeyRecord = { retired: string[]; revoked: string[] };

function parseKeyRecord(raw: string | null): SshKeyRecord {
  if (!raw) return { retired: [], revoked: [] };
  try {
    const value = JSON.parse(raw) as Partial<SshKeyRecord>;
    const strings = (list: unknown) =>
      Array.isArray(list) ? list.filter((item): item is string => typeof item === "string") : [];
    return { retired: strings(value.retired), revoked: strings(value.revoked) };
  } catch {
    return { retired: [], revoked: [] };
  }
}

/** `id`'s record as kept now. */
export async function sshKeyRecord(id: string): Promise<SshKeyRecord> {
  try {
    return parseKeyRecord(await getSecret(`${KEYS_PREFIX}${id}`));
  } catch {
    return { retired: [], revoked: [] };
  }
}

const recordWrites = new Map<string, Promise<unknown>>();

/** Changes `id`'s record, one change at a time. */
function updateKeyRecord(
  id: string,
  change: (record: SshKeyRecord) => SshKeyRecord,
): Promise<SshKeyRecord> {
  const run = async () => {
    const next = change(await sshKeyRecord(id));
    const name = `${KEYS_PREFIX}${id}`;
    if (next.retired.length === 0 && next.revoked.length === 0) await deleteSecret(name);
    else await setSecret(name, JSON.stringify(next));
    return next;
  };
  const write = (recordWrites.get(id) ?? Promise.resolve()).then(run, run);
  recordWrites.set(
    id,
    write.catch(() => undefined),
  );
  return write;
}

const withKey = (list: string[], key: string) => (list.includes(key) ? list : [...list, key]);
const withoutKey = (list: string[], key: string) => list.filter((known) => known !== key);

/**
 * Notes a key this desktop is about to stop using for `id`, before its
 * identity is dropped: it is revoked there later. One the computer already
 * confirmed gone needs nothing.
 */
export function retireSshKey(id: string, key: string): Promise<SshKeyRecord> {
  return updateKeyRecord(id, (record) =>
    record.revoked.includes(key) ? record : { ...record, retired: withKey(record.retired, key) },
  );
}

/** A retired key that is back in use: a Pair again that did not finish. */
export function unretireSshKey(id: string, key: string): Promise<SshKeyRecord> {
  return updateKeyRecord(id, (record) => ({
    ...record,
    retired: withoutKey(record.retired, key),
  }));
}

function noteSshKeyRevoked(id: string, key: string): Promise<SshKeyRecord> {
  return updateKeyRecord(id, (record) => ({
    retired: withoutKey(record.retired, key),
    revoked: withKey(record.revoked, key),
  }));
}

/** Forgets `id`'s record: the computer was removed here. */
export async function forgetSshKeyRecord(id: string): Promise<void> {
  await updateKeyRecord(id, () => ({ retired: [], revoked: [] }));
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
 * not connected), and records each one the computer confirmed: its answer,
 * or its "no device paired with that key". True when every key is now
 * confirmed gone, earlier confirmations included. Put this device's own
 * current key last: the computer ends the session its revoke came over.
 */
export async function revokeSshKeys(
  id: string,
  keys: readonly string[],
  client: SshRevoker | null,
): Promise<boolean> {
  let all = true;
  for (const key of keys) {
    if ((await sshKeyRecord(id)).revoked.includes(key)) continue;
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
    await noteSshKeyRevoked(id, key);
  }
  return all;
}

const retiredRevokes = new Map<string, Promise<boolean>>();

/**
 * Revokes `id`'s retired keys over `client`, the session of the key that
 * replaced them; true once none is left. Called after Pair again's new key
 * said hello, and on every later connect until it worked.
 */
export function revokeRetiredSshKeys(id: string, client: SshRevoker): Promise<boolean> {
  const running = retiredRevokes.get(id);
  if (running) return running;
  const run = (async () => {
    try {
      const { retired } = await sshKeyRecord(id);
      return retired.length === 0 ? true : await revokeSshKeys(id, retired, client);
    } finally {
      retiredRevokes.delete(id);
    }
  })();
  retiredRevokes.set(id, run);
  return run;
}
