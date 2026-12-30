import { RelayMintError, remoteSessionKey, SecureTransport } from "@/lib/client/secure";
import type { TransportFactory } from "@/lib/client/types";

import {
  onActiveRemoteChange,
  onRemoteDescriptorChange,
  pathsFor,
  readActiveRemote,
  remoteDescriptor,
} from "./active";
import { mintRelayUrlFor, relaySockets } from "./session";
import { keepTicketFor } from "./sessionTickets";
import { machineAdmitted, machineAdmittedNow, noteMachineRefused } from "./switchGate";

/**
 * Builds the secure transport for one machine on the account: the machine in
 * use, or another one kept connected beside it (ADR-115).
 *
 * The direct/tailnet addresses come from `/v1/machines` and are read again on
 * every re-dial (`latestPaths`), so a refresh that learns a new address is
 * used without a reconnect. Each new relay socket gets a fresh URL because
 * its access token and DPoP proof are short-lived. A mint that fails
 * says why (`RelayMintError`) instead of looking like "no route". Nothing
 * here waits on Connect before the first dial: the switch check uses this
 * device's last answer, and the relay URL is minted while the direct paths
 * are already dialing.
 */
export function createRemoteTransportFactory(boundMachineId?: string): TransportFactory {
  // A client is built for one machine (ADR-115). Without an id it is the
  // machine in use when the first dial is made, and it stays that one: a
  // computer brought to the front later has its own client, so this one
  // never reads another machine's descriptor.
  let machineId = boundMachineId ?? null;
  return (context) => {
    machineId ??= readActiveRemote()?.machineId ?? null;
    const bound = machineId;
    const active = bound === null ? null : remoteDescriptor(bound);
    return new SecureTransport(context, {
      remote: active
        ? {
            daemonPublic: active.daemonNoiseKey,
            machineId: active.machineId,
            paths: pathsFor(active),
            sessionKey: remoteSessionKey(active.machineId),
            keepTicket: () => keepTicketFor(active.machineId),
            latestPaths: () => {
              const current = remoteDescriptor(active.machineId);
              return current ? pathsFor(current) : null;
            },
            // A machine-list refresh that changes this machine's addresses
            // reaches the running session at once (`refreshActiveAddresses`).
            watchPaths: (listener) => {
              const stopActive = onActiveRemoteChange((current) => {
                if (current?.machineId === active.machineId) listener();
              });
              const stopKnown = onRemoteDescriptorChange(active.machineId, () => listener());
              return () => {
                stopActive();
                stopKnown();
              };
            },
          }
        : null,
      // A machine switched off for the account is never dialed, not even on
      // a direct path. One this device last saw on is dialed at once, and
      // Connect's own answer is heard beside the dial (ADR-113): switched
      // off elsewhere meanwhile, it is left as soon as the first machine read
      // says so. One last seen off waits for that read, as it may be back on.
      admit: active
        ? async () => {
            const admitted =
              machineAdmittedNow(active.machineId) || (await machineAdmitted(active.machineId));
            if (!admitted) noteMachineRefused(active.machineId);
            return admitted;
          }
        : null,
      confirmAdmission: active
        ? async () => {
            const admitted = await machineAdmitted(active.machineId);
            if (!admitted) noteMachineRefused(active.machineId);
            return admitted;
          }
        : null,
      relaySockets: active ? relaySockets : null,
      mintRelayUrl: async () => {
        const current = bound === null ? null : remoteDescriptor(bound);
        if (!current?.relay) return null;
        let url: string | null;
        try {
          url = await mintRelayUrlFor(current.machineId);
        } catch (error) {
          if (error instanceof RelayMintError) throw error;
          // Signing the proof or reading credentials failed: treat it as
          // unreachable, a direct path may still work.
          throw new RelayMintError("network", error instanceof Error ? error.message : undefined);
        }
        // No credentials on this device: the relay needs a sign-in.
        if (url === null) throw new RelayMintError("signed_out");
        return url;
      },
    });
  };
}
