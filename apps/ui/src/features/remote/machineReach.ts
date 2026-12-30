/**
 * Which machines on the account this device may reach, and which take new
 * work from it (ADR-138).
 *
 * One rule for every place that opens a session of its own to another
 * machine: the computers this device keeps connected (`machineSync.ts`),
 * Settings → Harnesses and remote rein updates. A machine is reached when
 * rein-connect does not refuse the link and either the account vouches for
 * its daemon key (ADR-097) or this device compared its code (`verified.ts`).
 * A machine removed on this device (`removedMachines.ts`) takes no new work
 * from it until Add back, whatever its trust.
 *
 * Whether this device may *install* there is not decided here: that is the
 * admin scope the machine's own handshake reports, so a read-only device
 * still sees the versions.
 */
import { useMemo } from "react";
import type { MachineSummary } from "@/gen";
import { machineEnabled } from "@/lib/host-switch";
import {
  getRemoteState,
  machineLink,
  remoteDescriptorFor,
  remoteUsesFixtures,
  useRemote,
} from "./remoteStore";
import { isRemovedHere, useRemovedMachines } from "./removedMachines";
import { isVerified, type VerifiedMachines } from "./verified";

/** What the trust rule reads. */
export type TrustInput = {
  /** This device's own id on the account, for the allowlist. */
  deviceId: string | null;
  verified: VerifiedMachines | null;
  /** rein-connect's link between this device and a machine. */
  link: (machineId: string) => "linked" | "unlinked" | "unknown";
  /** The daemon key rein-connect publishes for a machine, hex; null when none. */
  keyOf: (machineId: string) => string | null;
  /** The dev mock account: no keys or allowlist to check. */
  fixtures?: boolean;
};

/** Whether this device may open a session to `machine`, by the account's trust and link rules. */
export function machineTrusted(input: TrustInput, machine: MachineSummary): boolean {
  if (input.link(machine.id) === "unlinked") return false;
  if (input.fixtures) return true;
  const key = input.keyOf(machine.id);
  if (key === null) return false;
  return (
    machine.account_trusted === true || isVerified(input.verified, input.deviceId, machine.id, key)
  );
}

/**
 * Whether the account's answer takes back the trust in a computer already in
 * use: rein-connect lists this device's links and it is not among them, or it
 * publishes a daemon key that nobody vouches for and this device never
 * compared. What is not known (a link list not read, an allowlist not begun, no
 * key published) takes nothing back.
 */
export function trustWithdrawn(input: TrustInput, machine: MachineSummary): boolean {
  if (input.fixtures) return false;
  if (input.link(machine.id) === "unlinked") return true;
  const key = input.keyOf(machine.id);
  if (key === null || input.verified === null || machine.account_trusted === true) return false;
  return !isVerified(input.verified, input.deviceId, machine.id, key);
}

/** {@link machineTrusted} on what this device knows now. */
export function machineTrustedNow(machine: MachineSummary): boolean {
  const remote = getRemoteState();
  return machineTrusted(
    {
      deviceId: remote.device?.id ?? null,
      verified: remote.verified,
      link: (machineId) => machineLink(remote, machineId),
      keyOf: (machineId) => remoteDescriptorFor(machineId)?.daemonNoiseKey ?? null,
      fixtures: remoteUsesFixtures(),
    },
    machine,
  );
}

/** Why a machine takes no new work from this device. */
export type MachineSkip = "removed" | "turnedOff" | "offline" | "notPaired";

/**
 * Why `machine` takes no new work from this device now (a probe, a harness
 * list, an install), or `null` when it does. Work already asked of it keeps
 * its listener until it ends; this only stops new work. `online` overrides
 * the relay's word, for a machine this app is connected to itself.
 */
export function machineSkip(
  machine: MachineSummary,
  options: { online?: boolean } = {},
): MachineSkip | null {
  if (isRemovedHere(machine.id)) return "removed";
  if (!machineEnabled(machine)) return "turnedOff";
  if (!(options.online ?? machine.online)) return "offline";
  if (!machineTrustedNow(machine)) return "notPaired";
  return null;
}

/**
 * Whether the machine in front takes new work from this device: the app is
 * connected to it already, so only this device's removal and the account's
 * switch stop it, never the relay's online flag or the trust rule.
 */
export function frontSkip(machine: MachineSummary | undefined): MachineSkip | null {
  // On no account (a direct pairing, or the desktop's own daemon before it
  // named its machine): nothing on the account can switch it off.
  if (machine === undefined) return null;
  const skip = machineSkip(machine, { online: true });
  return skip === "removed" || skip === "turnedOff" ? skip : null;
}

/**
 * Everything {@link machineSkip} reads besides the machine list, as one value
 * that changes whenever any of it does: a page that shows or acts on the
 * rule re-reads it then (a removal or Add back, a code compared, the
 * account's links or devices).
 */
export function useReachInputs(): unknown {
  const removed = useRemovedMachines();
  const verified = useRemote((state) => state.verified);
  const devices = useRemote((state) => state.devices);
  const linked = useRemote((state) => state.linkedMachines);
  const linkedSupported = useRemote((state) => state.linkedSupported);
  const deviceId = useRemote((state) => state.device?.id ?? null);
  return useMemo(
    () => ({ removed, verified, devices, linked, linkedSupported, deviceId }),
    [removed, verified, devices, linked, linkedSupported, deviceId],
  );
}
