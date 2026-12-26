import type { LocalConnection } from "@/lib/platform/localDaemonShell";
import { ReinClient } from "./client";
import { clientProto, ReinRequestError } from "./errors";
import type { ClientOptions, Transport, TransportHandlers } from "./types";
import { WebSocketTransport } from "./ws";

/** The only addresses the token may go to: this computer's loopback. */
const LOOPBACK_WS = /^ws:\/\/127\.0\.0\.1:\d+\/ws$/;

/**
 * Retries for the daemon on this computer. A refused loopback dial costs
 * next to nothing, so a daemon that restarts is found again within seconds
 * rather than after the 15 s a network client may wait.
 */
const LOCAL_RECONNECT = { baseMs: 100, maxMs: 3_000 } satisfies ClientOptions["reconnect"];

/**
 * One connection to the desktop's own daemon, at the address the shell
 * verified for it (ADR-261). A shell that cannot name one is a daemon that
 * does not answer, and the client tries again as after any failed dial.
 */
export function verifiedLocalTransport(resolve: () => Promise<LocalConnection>): Transport {
  let socket: WebSocketTransport | null = null;
  let closed = false;

  async function dial(handlers: TransportHandlers) {
    let connection: LocalConnection | null = null;
    try {
      connection = await resolve();
    } catch {
      // No daemon of this user runs right now.
    }
    if (closed) return;
    if (!connection?.token || !LOOPBACK_WS.test(connection.wsUrl)) {
      handlers.onError({ kind: "noAnswer" });
      handlers.onClose({ code: 1006, reason: "", wasClean: false });
      return;
    }
    socket = new WebSocketTransport(connection.wsUrl, connection.token);
    socket.connect(handlers);
  }

  return {
    kind: "websocket",
    connect(handlers) {
      void dial(handlers);
    },
    send(data) {
      if (!socket) throw new ReinRequestError(clientProto("internal", "socketClosed"));
      socket.send(data);
    },
    close() {
      closed = true;
      socket?.close();
    },
  };
}

/**
 * A client for the desktop's own daemon. `url` is where it was at boot, for
 * display only; the token never travels with it.
 */
export function createVerifiedLocalClient(
  resolve: () => Promise<LocalConnection>,
  url: string,
  options: Pick<ClientOptions, "requestTimeoutMs" | "reconnect"> = {},
): ReinClient {
  return new ReinClient({
    ...options,
    reconnect: options.reconnect ?? LOCAL_RECONNECT,
    url,
    token: null,
    transportLabel: "direct",
    transportFactory: () => verifiedLocalTransport(resolve),
  });
}
