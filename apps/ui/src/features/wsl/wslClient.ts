/**
 * Direct loopback client for an installed WSL distribution's `reind` (ADR-179).
 *
 * Each WSL distribution listens on its own dedicated loopback port
 * (`127.0.0.1:47801..47899`), forwarded by WSL2 to Windows. Connecting directly
 * over loopback gives the desktop the fast path (and allows ADR-096 device
 * grant sign-in) while the phone and hosted web app reach the same computer
 * over the relay.
 */
import { ReinClient } from "@/lib/client/client";

export function createWslClient(wsUrl: string, token: string): ReinClient {
  return new ReinClient({
    url: wsUrl,
    token,
    transportLabel: "direct",
    requestTimeoutMs: 10_000,
    reconnect: { baseMs: 400, maxMs: 8_000, jitter: 0.2, maxAttempts: 10 },
  });
}
