/**
 * What the Add over SSH page and Settings → Hosts do with a computer added
 * over SSH (ADR-142): add it, pair it again, remove it. Loaded with those
 * screens, never at start.
 */

import { base64UrlToHex } from "@/features/remote/connect";
import { identity_public } from "@/gen/transport-wasm/rein_transport_wasm";
import { decodeDirectPairing, ensureDeviceIdentity } from "@/lib/client/secure";
import { loadTransportWasm } from "@/lib/client/wasm";
import { forgetSecret } from "@/lib/platform/secrets";
import { type SshAdded, type SshShell, sshShell } from "@/lib/platform/sshShell";
import { clientFor, connectedMachines, focusMachine, getState } from "@/lib/store/appStore";
import { sshMachineKey } from "@/lib/store/machines";

import { sshSessionKey } from "./sshClient";
import {
  forgetPendingPairing,
  noteSshComputerAdded,
  noteSshComputerRemoved,
  savePendingPairing,
} from "./sshComputers";

/** The shell, or a failure the view words as "only in the desktop app". */
export function requireShell(): SshShell {
  const shell = sshShell();
  if (!shell) throw { kind: "other", detail: "no desktop shell" };
  return shell;
}

/**
 * Keeps the pairing the shell minted and lists the computer, so the
 * connection layer connects to it and pairs on its first handshake.
 * The secret is read from the link here and never shown.
 */
export async function adoptAdded(added: SshAdded): Promise<void> {
  const pairing = await decodeDirectPairing(added.pairing);
  await savePendingPairing(added.computer.id, pairing.psk);
  noteSshComputerAdded({ ...added.computer, daemon_key: pairing.daemonPublic });
}

/** Mints a new pairing for a computer whose first one did not finish. */
export async function pairAgain(id: string): Promise<void> {
  const shell = requireShell();
  const uri = await shell.pairAgain(id);
  const pairing = await decodeDirectPairing(uri);
  await savePendingPairing(id, pairing.psk);
  // A fresh session with the new secret.
  forgetSecret(sshSessionKey(id));
  const list = await shell.computers();
  const computer = list.find((candidate) => candidate.id === id);
  if (computer) noteSshComputerAdded({ ...computer, daemon_key: pairing.daemonPublic });
  clientFor(sshMachineKey(id))?.reconnectNow();
}

/** This device's Noise key, hex: what the computer allowlisted. */
async function ownDeviceKey(): Promise<string> {
  await loadTransportWasm();
  const identity = await ensureDeviceIdentity();
  const own = JSON.parse(identity_public(identity)) as { noisePublic: string };
  return base64UrlToHex(own.noisePublic);
}

/**
 * Removes a computer added over SSH: revokes this device on it first, over
 * its forward, while that still works; then the shell stops the forward and
 * forgets it. Resolves whether the revoke reached the computer.
 */
export async function removeSshComputer(id: string): Promise<{ revoked: boolean }> {
  const shell = requireShell();
  const key = sshMachineKey(id);
  let revoked = false;
  const client = clientFor(key);
  const online =
    client !== null &&
    (getState().focus === key
      ? getState().connection.status === "online"
      : getState().elsewhere[key]?.connection.status === "online");
  if (client && online) {
    try {
      await client.request({ type: "revoke_direct_device", key: await ownDeviceKey() });
      revoked = true;
    } catch {
      // Removed here all the same; the person is told to revoke it there.
    }
  }
  await shell.remove(id);
  forgetPendingPairing(id);
  forgetSecret(sshSessionKey(id));
  noteSshComputerRemoved(id);
  return { revoked };
}

/** Brings a just-added computer to the front, once it is connected. */
export function openSshComputer(id: string): boolean {
  const key = sshMachineKey(id);
  return connectedMachines(getState()).includes(key) && focusMachine(key);
}
