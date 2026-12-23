/**
 * The connection to a computer the desktop added over SSH (ADR-142).
 *
 * It is the encrypted transport a direct pairing uses, dialed at the
 * desktop shell's forward on this computer's loopback (`127.0.0.1:<port>`),
 * which ends at the computer's own daemon. The first handshake presents the
 * one-time secret the add minted; every later one is the key this device
 * keeps for that computer alone, which that handshake allowlisted. The
 * forward's port is read on every dial, so a forward the shell moved to
 * another port is followed.
 */
import { ReinClient } from "@/lib/client/client";
import { DEFAULT_WS_URL } from "@/lib/client/config";
import {
  createSecureTransportFactory,
  type PathConfig,
  remoteSessionKey,
} from "@/lib/client/secure";
import { sshShell } from "@/lib/platform/sshShell";
import { sshMachineKey } from "@/lib/store/machines";

import {
  forgetPendingPairing,
  onSshComputersChange,
  pendingPairing,
  sshComputer,
  sshIdentity,
} from "./sshComputers";

/** The `/secure` address of `id`'s forward, as it is now. */
export function sshPaths(id: string): PathConfig[] | null {
  const computer = sshComputer(id);
  if (!computer || computer.port <= 0) return null;
  return [{ kind: "direct", endpoint: `ws://127.0.0.1:${computer.port}/secure` }];
}

/** Where `id`'s resume ticket is kept, apart from every other computer's. */
export function sshSessionKey(id: string): string {
  return remoteSessionKey(sshMachineKey(id));
}

/** A client for `id`. Its computer must be in the list already. */
export function createSshClient(id: string): ReinClient {
  const computer = sshComputer(id);
  const secure = createSecureTransportFactory({
    remote: {
      daemonPublic: computer?.daemon_key ?? "",
      paths: sshPaths(id) ?? [],
      machineId: sshMachineKey(id),
      sessionKey: sshSessionKey(id),
      latestPaths: () => sshPaths(id),
      watchPaths: (listener) => onSshComputersChange(listener),
      pendingPsk: () => pendingPairing(id),
      onPaired: () => forgetPendingPairing(id),
      // This computer's own key for this device (ADR-142).
      identity: () => sshIdentity(id),
    },
  });
  return new ReinClient({
    url: DEFAULT_WS_URL,
    token: null,
    transportLabel: "encrypted",
    transportFactory: (context) => {
      // A client dial can skip network back-off. Leave authentication to the
      // shell: it retries keys on its own timer and waits for a new password
      // after a rejection. Extra login attempts can trigger server limits.
      const forward = sshComputer(id)?.forward;
      const signIn = typeof forward === "object" && forward.waiting.reason === "auth_needed";
      if (forward !== undefined && forward !== "up" && forward !== "connecting" && !signIn) {
        void sshShell()
          ?.reconnect(id)
          .catch(() => undefined);
      }
      return secure(context);
    },
    requestTimeoutMs: 10_000,
    reconnect: { baseMs: 400, maxMs: 8_000, jitter: 0.2, maxAttempts: 10 },
  });
}
