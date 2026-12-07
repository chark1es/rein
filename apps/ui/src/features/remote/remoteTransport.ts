import { RelayMintError, remoteSessionKey, SecureTransport } from "@/lib/client/secure";
import type { TransportFactory } from "@/lib/client/types";

import { onActiveRemoteChange, pathsFor, readActiveRemote } from "./active";
import { mintRelayUrlFor } from "./session";
import { machineAdmitted, noteMachineRefused } from "./switchGate";

/**
 * Builds the secure transport for the machine selected in Settings → Hosts.
 *
 * The direct/tailnet addresses come from `/v1/machines` and are read again on
 * every re-dial (`latestPaths`), so a refresh that learns a new address is
 * used without a reconnect. The relay URL is minted fresh for every attempt
 * because its access token and DPoP proof are short-lived; a mint that fails
 * says why (`RelayMintError`) instead of looking like "no route".
 */
export function createRemoteTransportFactory(): TransportFactory {
  return (context) => {
    const active = readActiveRemote();
    return new SecureTransport(context, {
      remote: active
        ? {
            daemonPublic: active.daemonNoiseKey,
            machineId: active.machineId,
            paths: pathsFor(active),
            sessionKey: remoteSessionKey(active.machineId),
            latestPaths: () => {
              const current = readActiveRemote();
              return current?.machineId === active.machineId ? pathsFor(current) : null;
            },
            // A machine-list refresh that changes this machine's addresses
            // reaches the running session at once (`refreshActiveAddresses`).
            watchPaths: (listener) =>
              onActiveRemoteChange((current) => {
                if (current?.machineId === active.machineId) listener();
              }),
          }
        : null,
      // A machine switched off for the account is never dialed, not even on
      // a direct path, and a cold start waits for Connect's answer first.
      admit: active
        ? async () => {
            const admitted = await machineAdmitted(active.machineId);
            if (!admitted) noteMachineRefused(active.machineId);
            return admitted;
          }
        : null,
      mintRelayUrl: async () => {
        const current = readActiveRemote();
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
