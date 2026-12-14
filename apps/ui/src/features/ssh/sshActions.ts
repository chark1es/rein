/**
 * What the Add over SSH page and Settings → Hosts do with a computer added
 * over SSH (ADR-142): add it, pair it again, remove it. Loaded with those
 * screens, never at start.
 */

import { base64UrlToHex } from "@/features/remote/connect";
import { identity_public } from "@/gen/transport-wasm/rein_transport_wasm";
import { decodeDirectPairing } from "@/lib/client/secure";
import { loadTransportWasm } from "@/lib/client/wasm";
import { forgetSecret } from "@/lib/platform/secrets";
import {
  type SshAdded,
  type SshFailure,
  type SshShell,
  sshShell,
} from "@/lib/platform/sshShell";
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
import { sshMachineKey } from "@/lib/store/machines";

import { sshSessionKey } from "./sshClient";
import {
  forgetPendingPairing,
  forgetSshIdentity,
  noteSshComputerAdded,
  noteSshComputerRemoved,
  savePendingPairing,
  sshIdentity,
} from "./sshComputers";

/** The connection errors that mean the computer refused the pairing for good. */
const REFUSED_CODES: ReadonlySet<string> = new Set(["unauthorized", "forbidden", "unsupported"]);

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
        REFUSED_CODES.has(connection.error.code);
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

/** Forgets everything this device keeps for `id`, after the shell let it go. */
async function forgetLocally(id: string): Promise<void> {
  const key = sshMachineKey(id);
  await forgetSavedThreadsOf(key);
  forgetPendingPairing(id);
  forgetSecret(sshSessionKey(id));
  await forgetSshIdentity(id).catch(() => undefined);
  noteSshComputerRemoved(id);
}

/**
 * Keeps the pairing the shell minted, lists the computer so the connection
 * layer pairs on its first handshake, and resolves once that handshake's
 * authenticated hello arrived. A pairing the computer refuses leaves nothing
 * behind (the shell forgets the computer too), so trying again starts clean;
 * the failure goes to the caller. The secret is read from the link here and
 * never shown.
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
}

/**
 * Mints a new pairing for a computer whose first one did not finish, or
 * whose key was revoked there, with a fresh key for it. Resolves once the new
 * pairing's authenticated hello arrived.
 */
export async function pairAgain(id: string): Promise<void> {
  const shell = requireShell();
  const uri = await shell.pairAgain(id);
  const pairing = await decodeDirectPairing(uri);
  // A key the computer revoked never pairs again: a new one does.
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
  const live = clientFor(sshMachineKey(id));
  live?.stop();
  live?.reconnectNow();
  await hello;
}

/** The key `id` knows this device by, hex: what Remove revokes there. */
async function ownKeyFor(id: string): Promise<string> {
  await loadTransportWasm();
  const own = JSON.parse(identity_public(await sshIdentity(id))) as { noisePublic: string };
  return base64UrlToHex(own.noisePublic);
}

/**
 * Removes a computer added over SSH: revokes this device's key for it there
 * first, over its tunnel, while that still works; then the shell stops the
 * tunnel and forgets it. The computer answers the revoke before it ends the
 * session the revoke came over, so an answer is the confirmation. Resolves
 * whether the revoke reached the computer. A shell that could not forget it
 * throws, and the computer stays listed so Remove can be tried again.
 */
export async function removeSshComputer(id: string): Promise<{ revoked: boolean }> {
  const shell = requireShell();
  const key = sshMachineKey(id);
  let revoked = false;
  const client = clientFor(key);
  const online = client !== null && sliceFor(key)?.connection.status === "online";
  if (client && online) {
    try {
      await client.request({ type: "revoke_direct_device", key: await ownKeyFor(id) });
      revoked = true;
    } catch {
      // Removed here all the same; the person is told to revoke it there.
    }
  }
  await shell.remove(id);
  await forgetLocally(id);
  return { revoked };
}

/** Brings a just-added computer to the front, once it is connected. */
export function openSshComputer(id: string): boolean {
  const key = sshMachineKey(id);
  return connectedMachines(getState()).includes(key) && focusMachine(key);
}
