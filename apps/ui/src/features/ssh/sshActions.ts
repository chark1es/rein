/**
 * What the Add over SSH page and Settings → Hosts do with a computer added
 * over SSH (ADR-142): add it, pair it again, remove it. Loaded with those
 * screens, never at start.
 */

import { decodeDirectPairing } from "@/lib/client/secure";
import { forgetSecret } from "@/lib/platform/secrets";
import { type SshAdded, type SshFailure, type SshShell, sshShell } from "@/lib/platform/sshShell";
import {
  clientFor,
  connectedMachines,
  focusMachine,
  forgetSavedThreadsOf,
  getState,
  onMachineReady,
  sliceFor,
  store,
} from "@/lib/store/appStore";
import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";
import { sshMachineKey } from "@/lib/store/machines";

import { sshSessionKey } from "./sshClient";
import {
  forgetPendingPairing,
  forgetSshIdentity,
  holdRetiredRevokes,
  keptSshIdentity,
  keysUnreadable,
  noteSshComputerAdded,
  noteSshComputerRemoved,
  publicKeyOf,
  restoreSshIdentity,
  revokeRetiredSshKeys,
  revokeSshKeys,
  SSH_REFUSED_CODES,
  savePendingPairing,
  sshKeysToRevoke,
} from "./sshComputers";

/** How long a new pairing may take to finish its first authenticated hello. */
export const HELLO_TIMEOUT_MS = 45_000;

/** The shell, or a failure the view words as "only in the desktop app". */
export function requireShell(): SshShell {
  const shell = sshShell();
  if (!shell) throw { kind: "other", detail: "no desktop shell" };
  return shell;
}

/**
 * Waits for `id`'s first authenticated hello over its tunnel: the pairing
 * worked only then. Rejects with a `pair_failed` failure when the computer
 * refuses the handshake for good (a spent or wrong secret, a revoked key), or
 * when nothing answered in `timeoutMs`. Call it before the connection starts:
 * a refusal left over from an earlier attempt is not this one's answer until
 * the connection has been seen trying again.
 */
export function waitForSshHello(
  id: string,
  { timeoutMs = HELLO_TIMEOUT_MS }: { timeoutMs?: number } = {},
): Promise<void> {
  const key = sshMachineKey(id);
  return new Promise<void>((resolve, reject) => {
    let done = false;
    let tried = false;
    const finish = (failure: SshFailure | null) => {
      if (done) return;
      done = true;
      stopReady();
      stopStore();
      clearTimeout(timer);
      if (failure) reject(failure);
      else resolve();
    };
    const stopReady = onMachineReady((ready) => {
      if (ready === key) finish(null);
    });
    const check = () => {
      if (!connectedMachines(getState()).includes(key)) return;
      const connection = sliceFor(key)?.connection;
      if (!connection) return;
      // A close retrying cannot fix: the computer refused this key or secret.
      const refused =
        connection.status === "offline" &&
        connection.error !== null &&
        SSH_REFUSED_CODES.has(connection.error.code);
      if (!refused) {
        tried = true;
        return;
      }
      if (tried) {
        finish({
          kind: "pair_failed",
          detail: connection.error?.message ?? "the computer refused the pairing",
        });
      }
    };
    const stopStore = store.subscribe(check);
    const timer = setTimeout(
      () =>
        finish({
          kind: "pair_failed",
          detail: "the computer did not finish the pairing in time",
        }),
      timeoutMs,
    );
    check();
  });
}

/**
 * Forgets everything this device keeps for `id`, after the shell let it go:
 * its saved threads, secrets and identity. The keys it paired stay on the
 * shell's ledger (ADR-142) until the computer confirms each revoke: adding
 * the same computer again revokes them over the new session.
 */
async function forgetLocally(id: string): Promise<void> {
  const key = sshMachineKey(id);
  tellThreadsForgotten((target) => target === key);
  await forgetSavedThreadsOf(key);
  forgetPendingPairing(id);
  forgetSecret(sshSessionKey(id));
  await forgetSshIdentity(id).catch(() => undefined);
  noteSshComputerRemoved(id);
}

/**
 * Keeps the pairing the shell minted, lists the computer so the connection
 * layer pairs on its first handshake, and resolves once that handshake's
 * authenticated hello arrived. The key that handshake uses is on the shell's
 * ledger before it leaves this desktop, so a pairing the computer accepted
 * but whose hello never came back is still revoked later: over the session
 * of an Add tried again, or by Remove. A failed add leaves no row behind
 * (the shell forgets the computer too); the failure goes to the caller. The
 * secret is read from the link here and never shown.
 */
export async function adoptAdded(added: SshAdded): Promise<void> {
  const id = added.computer.id;
  const pairing = await decodeDirectPairing(added.pairing);
  // A fresh key for this computer: one left from an earlier add of the
  // same id never applies.
  await forgetSshIdentity(id);
  await savePendingPairing(id, pairing.psk);
  const hello = waitForSshHello(id);
  noteSshComputerAdded({ ...added.computer, daemon_key: pairing.daemonPublic });
  try {
    await hello;
  } catch (failure) {
    await requireShell()
      .remove(id)
      .catch(() => undefined);
    await forgetLocally(id);
    throw failure;
  }
  // Keys an earlier attempt at this computer left on the ledger.
  const client = clientFor(sshMachineKey(id));
  if (client) void revokeRetiredSshKeys(id, client).catch(() => undefined);
}

/** Ends `id`'s session so the next dial uses the identity and secret kept now. */
function redial(id: string): void {
  const live = clientFor(sshMachineKey(id));
  live?.stop();
  live?.reconnectNow();
}

/**
 * Mints a new pairing for a computer whose first one did not finish, or
 * whose key was revoked there, with a fresh key for it. Resolves once the new
 * pairing's authenticated hello arrived and the computer was asked to revoke
 * the key it replaced.
 *
 * No key is ever just dropped (ADR-142): every one is on the shell's ledger
 * before its first use, and leaves it only once the computer confirmed its
 * revoke. The replaced one is revoked over the new key's session once that
 * works, on a later connect if that did not, and by Remove at the latest. If
 * the new pairing does not finish, the old key comes back, so a connection
 * that still worked keeps working; the new key, which the computer may have
 * allowlisted meanwhile, stays on the ledger to be revoked.
 *
 * Stops before changing anything when the kept key cannot be read: that is
 * not "no key", and a key the computer trusts is never set aside unrecorded.
 */
export async function pairAgain(id: string, password?: string): Promise<void> {
  const shell = requireShell();
  let previous: string | null;
  try {
    previous = await keptSshIdentity(id);
    if (previous !== null) await shell.recordKey(id, await publicKeyOf(previous));
  } catch (error) {
    throw keysUnreadable(error);
  }
  const release = holdRetiredRevokes(id);
  try {
    const uri = await shell.pairAgain(id, password);
    const pairing = await decodeDirectPairing(uri);
    // The next handshake makes a fresh key, written to the ledger first.
    await forgetSshIdentity(id);
    await savePendingPairing(id, pairing.psk);
    // A fresh session with the new secret.
    forgetSecret(sshSessionKey(id));
    const hello = waitForSshHello(id);
    const list = await shell.computers();
    const computer = list.find((candidate) => candidate.id === id);
    if (computer) noteSshComputerAdded({ ...computer, daemon_key: pairing.daemonPublic });
    // A session that still works holds the old key: end it, so the next one
    // pairs with the new key and secret.
    redial(id);
    try {
      await hello;
    } catch (failure) {
      if (previous !== null) await restoreSshIdentity(id, previous);
      else await forgetSshIdentity(id);
      forgetPendingPairing(id);
      forgetSecret(sshSessionKey(id));
      redial(id);
      throw failure;
    }
  } finally {
    release();
  }
  const client = clientFor(sshMachineKey(id));
  if (client) await revokeRetiredSshKeys(id, client);
}

/**
 * Removes a computer added over SSH: revokes every key this desktop paired
 * with it there first (every key on the shell's ledger, this device's current
 * one last), over its tunnel, while that still works; then the shell stops
 * the tunnel and forgets it. The computer answers a revoke before it ends the
 * session the revoke came over, so an answer is the confirmation. Resolves
 * whether every key is confirmed gone; one that is not stays on the ledger
 * after the row goes, and is revoked when the computer is added again.
 *
 * Reads strictly first: a keychain or ledger that cannot be read stops Remove
 * with a `keys_unreadable` failure before anything is sent or forgotten, and
 * the row stays so it can be tried again. A shell that could not forget it
 * throws too, and the computer stays listed.
 */
export async function removeSshComputer(id: string): Promise<{ revoked: boolean }> {
  const shell = requireShell();
  const key = sshMachineKey(id);
  let keys: string[];
  try {
    ({ keys } = await sshKeysToRevoke(id));
  } catch (error) {
    throw keysUnreadable(error);
  }
  const client = clientFor(key);
  const online = client !== null && sliceFor(key)?.connection.status === "online";
  // Removed here all the same when one is not confirmed; the person is told
  // to revoke it there, and the ledger keeps it.
  const revoked = await revokeSshKeys(id, keys, online ? client : null);
  await shell.remove(id);
  await forgetLocally(id);
  return { revoked };
}

/** Brings a just-added computer to the front, once it is connected. */
export function openSshComputer(id: string): boolean {
  const key = sshMachineKey(id);
  return connectedMachines(getState()).includes(key) && focusMachine(key);
}
