import { ReinClient } from "@/lib/client/client";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import type { Transport, TransportHandlers } from "@/lib/client/types";
import { WebSocketTransport } from "@/lib/client/ws";
import { wslShell } from "@/lib/platform/wslShell";

// machineSync passes the address and opaque handle from the snapshot. Resolve
// once at construction so later port reuse cannot change this client's distro.
const handles = new Map<string, string>();
const active = new Map<string, Set<() => void>>();

export function syncWslDistroEndpoints(entries: ReadonlyArray<{ name: string; token?: string }>) {
  handles.clear();
  for (const entry of entries) if (entry.token) handles.set(entry.token, entry.name);
}

export function invalidateWslEndpoint(distro: string) {
  for (const close of [...(active.get(distro.toLowerCase()) ?? [])]) close();
}

export function resetWslClientsForTests() {
  for (const name of active.keys()) invalidateWslEndpoint(name);
  handles.clear();
}

// Each ReinClient retry gets a new, single-use shell bridge. Never fall back to
// sending snapshot or boot credentials to a previously observed port.
function verifiedTransport(distro: string): Transport {
  let socket: WebSocketTransport | undefined;
  let handlers: TransportHandlers | undefined;
  const key = distro.toLowerCase();
  function close() {
    handlers = undefined;
    socket?.close();
    socket = undefined;
    const set = active.get(key);
    set?.delete(invalidate);
    if (!set?.size) active.delete(key);
  }
  function invalidate() {
    const previous = handlers;
    close();
    previous?.onError({ kind: "noAnswer" });
    previous?.onClose({ code: 1006, reason: "", wasClean: false });
  }
  async function dial() {
    const endpoint = distro ? await wslShell()?.connectEndpoint?.(distro) : undefined;
    if (!handlers) return;
    if (
      !endpoint?.token ||
      !endpoint.journalId ||
      endpoint.distro.toLowerCase() !== key ||
      !/^ws:\/\/127\.0\.0\.1:\d+\/ws$/.test(endpoint.wsUrl)
    )
      return invalidate();
    socket = new WebSocketTransport(endpoint.wsUrl, endpoint.token);
    socket.connect({
      ...handlers,
      onClose(frame) {
        const previous = handlers;
        close();
        previous?.onClose(frame);
      },
    });
  }
  return {
    kind: "websocket",
    connect(next) {
      handlers = next;
      const set = active.get(key) ?? new Set();
      active.set(key, set);
      set.add(invalidate);
      void dial().catch(invalidate);
    },
    close,
    send(data) {
      if (!socket) throw new ReinRequestError(clientProto("internal", "socketClosed"));
      socket.send(data);
    },
  };
}

export function createWslClient(wsUrl: string, handle: string): ReinClient {
  const distro = handles.get(handle) ?? "";
  return new ReinClient({
    url: wsUrl,
    transportLabel: "direct",
    // Its own loopback: pages go through the tunnel (ADR-205).
    sharesLoopback: false,
    transportFactory: () => verifiedTransport(distro),
    requestTimeoutMs: 10_000,
    reconnect: { baseMs: 400, maxMs: 8_000, jitter: 0.2, maxAttempts: 10 },
  });
}

export function createWslPrimaryClient(distro: string, url: string, _handle: string): ReinClient {
  return new ReinClient({
    url,
    transportLabel: "direct",
    sharesLoopback: false,
    transportFactory: () => verifiedTransport(distro),
  });
}
