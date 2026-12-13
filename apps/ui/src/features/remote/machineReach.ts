/**
 * Which machines on the account this device may reach, and which take new
 * work from it (ADR-138).
 *
 * One rule for every place that opens a session of its own to another
 * machine: the computers this device keeps connected (`machineSync.ts`),
 * Settings → Harnesses and remote rein updates. A machine is reached when
 * rein-connect does not refuse the link and either the account vouches for
 * its daemon key (ADR-097) or this device compared its code (`verified.ts`).
 *
 * Whether this device may *install* there is not decided here: that is the
 * admin scope the machine's own handshake reports, so a read-only device
 * still sees the versions.
 */
import type { MachineSummary } from "@/gen";
import { machineEnabled } from "@/lib/host-switch";
import {
  getRemoteState,
  machineLink,
  remoteDescriptorFor,
  remoteUsesFixtures,
} from "./remoteStore";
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
export type MachineSkip = "turnedOff" | "offline" | "notPaired";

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
  if (!machineEnabled(machine)) return "turnedOff";
  if (!(options.online ?? machine.online)) return "offline";
  if (!machineTrustedNow(machine)) return "notPaired";
  return null;
}
