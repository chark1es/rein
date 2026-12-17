/**
 * Direct loopback client for an installed WSL distribution's `reind` (ADR-179).
 *
 * Each WSL distribution listens on its own dedicated loopback port
 * (`127.0.0.1:47801..47899`), forwarded by WSL2 to Windows.
 *
 * Security binding (GPT P0-4 / Opus P2-1):
 * - On EVERY connect AND every automatic redial, the transport asks the desktop
 *   shell (`wsl_connect_endpoint(distro)`) to cryptographically verify the
 *   listener via `/loopback-proof` (`HMAC-SHA256(token, nonce || journal_id)`)
 *   and return the freshly verified `{ wsUrl, token }` BEFORE opening any
 *   WebSocket.
 * - If the listener fails verification (for example, a different process took
 *   over the port between a successful connect and a redial, or a Windows
 *   process shadows the port in the host namespace), NO WebSocket is opened and
 *   NO bearer token is ever disclosed.
 * - When the desktop shell reports an endpoint change or invalidation (port
 *   reallocation, journal change, or `verified === false`), `invalidateWslEndpoint`
 *   immediately tears down any live socket for that distro (including
 *   `LOCAL_MACHINE` in WSL-only mode) so the next dial re-verifies against the
 *   new endpoint.
 */
import { ReinClient } from "@/lib/client/client";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import type { Transport, TransportHandlers } from "@/lib/client/types";
import { WebSocketTransport } from "@/lib/client/ws";
import { wslShell } from "@/lib/platform/wslShell";

const activeTransports = new Map<string, Set<() => void>>();
const wsUrlToDistro = new Map<string, string>();

/** Updates the loopback `wsUrl -> distro` lookup used by `createWslClient`. */
export function syncWslDistroEndpoints(
  entries: ReadonlyArray<{ name: string; wsUrl?: string }>,
): void {
  for (const entry of entries) {
    if (entry.wsUrl) {
      wsUrlToDistro.set(entry.wsUrl, entry.name);
    }
  }
}

/** Resolves the distro name previously registered for a loopback `wsUrl`. */
export function distroNameForWsUrl(wsUrl: string): string | null {
  return wsUrlToDistro.get(wsUrl) ?? null;
}

/**
 * Tears down any live or in-flight WSL transport for `distro` (both
 * `wsl:<distro>` secondary clients and `LOCAL_MACHINE` in WSL-only mode) so
 * `ReinClient` immediately redials through `wsl_connect_endpoint`.
 */
export function invalidateWslEndpoint(distro: string): void {
  const key = distro.toLowerCase();
  const callbacks = activeTransports.get(key);
  if (!callbacks) return;
  for (const invalidate of [...callbacks]) {
    invalidate();
  }
}

/** Test hook to clear tracked transports and URL mappings. */
export function resetWslClientsForTests(): void {
  for (const callbacks of [...activeTransports.values()]) {
    for (const invalidate of [...callbacks]) invalidate();
  }
  activeTransports.clear();
  wsUrlToDistro.clear();
}

function createVerifiedWslTransport(
  distro: string,
  fallbackWsUrl: string,
  fallbackToken: string | null,
): Transport {
  let inner: WebSocketTransport | null = null;
  let closedByClient = false;
  let closeEmitted = false;
  let activeHandlers: TransportHandlers | null = null;
  const key = distro.toLowerCase();

  const unregister = () => {
    const set = activeTransports.get(key);
    if (!set) return;
    set.delete(invalidate);
    if (set.size === 0) activeTransports.delete(key);
  };

  const emitDrop = (reason: string) => {
    if (closedByClient || closeEmitted) return;
    closeEmitted = true;
    unregister();
    activeHandlers?.onError({ kind: "noAnswer" });
    activeHandlers?.onClose({ code: 1006, reason, wasClean: false });
  };

  const invalidate = () => {
    if (closedByClient || closeEmitted) return;
    inner?.close();
    inner = null;
    emitDrop("wsl endpoint invalidated");
  };

  return {
    kind: "websocket",
    connect(handlers) {
      closedByClient = false;
      closeEmitted = false;
      activeHandlers = handlers;
      let set = activeTransports.get(key);
      if (!set) {
        set = new Set();
        activeTransports.set(key, set);
      }
      set.add(invalidate);

      const shell = wslShell();
      if (!shell?.connectEndpoint) {
        // Non-desktop test environments without a `connectEndpoint` bridge fall
        // back to the explicitly provided loopback URL and token.
        if (!fallbackToken) {
          emitDrop("wsl endpoint unverified");
          return;
        }
        inner = new WebSocketTransport(fallbackWsUrl, fallbackToken);
        inner.connect({
          ...handlers,
          onClose(frame) {
            if (closedByClient || closeEmitted) return;
            closeEmitted = true;
            unregister();
            handlers.onClose(frame);
          },
        });
        return;
      }

      void shell.connectEndpoint(distro).then(
        (endpoint) => {
          if (closedByClient || closeEmitted) return;
          if (!endpoint?.wsUrl || !endpoint.token) {
            emitDrop("wsl endpoint unverified");
            return;
          }
          wsUrlToDistro.set(endpoint.wsUrl, endpoint.distro || distro);
          inner = new WebSocketTransport(endpoint.wsUrl, endpoint.token);
          inner.connect({
            ...handlers,
            onClose(frame) {
              if (closedByClient || closeEmitted) return;
              closeEmitted = true;
              unregister();
              handlers.onClose(frame);
            },
          });
        },
        () => {
          // Cryptographic proof failed (listener stopped, swapped, or shadowed):
          // NEVER open a WebSocket and NEVER disclose a cached bearer token.
          emitDrop("wsl endpoint proof failed");
        },
      );
    },
    send(data) {
      if (!inner) {
        throw new ReinRequestError(clientProto("internal", "socketClosed"));
      }
      inner.send(data);
    },
    close() {
      closedByClient = true;
      unregister();
      inner?.close();
      inner = null;
    },
  };
}

/**
 * Direct loopback client for a secondary WSL distribution (`wsl:<distro>`).
 * Resolves `distro` from `wsUrl` when omitted so callers like `machineSync.ts`
 * automatically get per-connect/redial cryptographic verification.
 */
export function createWslClient(wsUrl: string, token: string, distro?: string): ReinClient {
  const resolvedDistro = distro ?? distroNameForWsUrl(wsUrl);
  if (resolvedDistro) {
    wsUrlToDistro.set(wsUrl, resolvedDistro);
  }
  return new ReinClient({
    url: wsUrl,
    token,
    transportLabel: "direct",
    ...(resolvedDistro
      ? {
          transportFactory: () => createVerifiedWslTransport(resolvedDistro, wsUrl, token),
        }
      : {}),
    requestTimeoutMs: 10_000,
    reconnect: { baseMs: 400, maxMs: 8_000, jitter: 0.2, maxAttempts: 10 },
  });
}

/**
 * Direct loopback client for `LOCAL_MACHINE` in WSL-only mode (`?wsl_primary=<distro>`).
 * Re-verifies the primary distro via `wsl_connect_endpoint` on every connect
 * and automatic redial, and follows port reallocations via `invalidateWslEndpoint`.
 */
export function createWslPrimaryClient(
  distro: string,
  fallbackWsUrl: string,
  fallbackToken: string,
): ReinClient {
  wsUrlToDistro.set(fallbackWsUrl, distro);
  return new ReinClient({
    url: fallbackWsUrl,
    token: fallbackToken,
    transportLabel: "direct",
    transportFactory: () => createVerifiedWslTransport(distro, fallbackWsUrl, fallbackToken),
  });
}
