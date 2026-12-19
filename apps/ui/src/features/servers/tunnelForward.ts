/**
 * Joins a shell's local forward to a computer's preview tunnels (ADR-158).
 *
 * Each connection a page makes to `127.0.0.1:<port>` in the shell becomes one
 * tunnel to the dev server on the computer that runs it. Bytes go both ways
 * as `tunnel_data` frames inside the encrypted connection; credit goes back as
 * `tunnel_ack` frames, so neither side ever holds more than one window:
 *
 * - page → server: the shell reads a window past what the daemon acknowledged,
 *   and each daemon ack is handed to the shell as credit;
 * - server → page: each chunk is written to the page's socket before it is
 *   acknowledged, and the first ack (0) tells the daemon the stream id is
 *   known here, so no byte arrives before its stream.
 *
 * Acknowledgements are batched (ADR-205): a page's writes are acknowledged
 * once its queue of writes drains, or every [`ACK_EVERY`] bytes, and only one
 * credit call per connection is in flight in the shell at a time, the latest
 * total going next.
 *
 * A daemon connection that ends takes its tunnels with it: they close in the
 * shell at once, and a page that retries opens new ones on the next
 * connection. A `degraded` path that keeps the same encrypted session is not
 * an end, so its sockets and tunnels carry on once the path is back. The
 * forward itself outlives reconnects.
 */

import type { ResponseBody, TunnelCloseReason } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import type { ForwardBridge, ForwardEvent } from "@/lib/platform/portForward";

/** The parts of a client a forward uses. */
export type TunnelLink = {
  open(threadId: string, port: number): Promise<number>;
  close(streamId: number): void;
  send(frame: Uint8Array): void;
  onBinary(listener: (data: ArrayBuffer) => void): () => void;
  onClosed(listener: (streamId: number, reason: TunnelCloseReason) => void): () => void;
  /** The daemon connection ended: every tunnel on it is gone. */
  onDown(listener: () => void): () => void;
};

export function linkFor(client: ReinClient): TunnelLink {
  return {
    async open(threadId, port) {
      const answer = (await client.request({
        type: "local_servers",
        request: { type: "open_tunnel", thread_id: threadId, port },
      })) as ResponseBody;
      // i18n-ignore-next-line: a protocol error, never shown; the connection is just dropped
      if (answer.type !== "tunnel_opened") throw new Error("unexpected answer to open_tunnel");
      return answer.stream_id;
    },
    close(streamId) {
      void client
        .request({ type: "local_servers", request: { type: "close_tunnel", stream_id: streamId } })
        .catch(() => undefined);
    },
    send: (frame) => client.sendBinary(frame),
    onBinary: (listener) => client.onBinary(listener),
    onClosed: (listener) =>
      client.onTunnelClosed(({ streamId, reason }) => listener(streamId, reason)),
    // Not `onStatus`: a degraded path keeps the session and its tunnels.
    onDown: (listener) => client.onSessionEnd(listener),
  };
}

type Connection = {
  conn: number;
  streamId: number | null;
  /** Page bytes read before the tunnel opened, and whether the page ended. */
  pending: Uint8Array[];
  pendingEof: boolean;
  /** Server bytes written to the page, for the ack. */
  written: number;
  /** The total last acknowledged to the daemon. */
  acked: number;
  /** Writes queued for the page and not finished. */
  queued: number;
  /** Keeps writes to the page in order. */
  writes: Promise<void>;
  /** The newest credit the daemon gave, and whether a credit call is out. */
  credit: number;
  crediting: boolean;
  closed: boolean;
};

/** Bytes written to the page that are acknowledged even while more wait. */
export const ACK_EVERY = 128 * 1024;

/** One forward: its local port, and how to stop it. */
export type ActiveForward = {
  localPort: number;
  /** Where its page loads: `http://localhost:<port>` when the shell checked IPv6 too. */
  origin: string;
  stop(): void;
  /** Open page connections, for tests and the forward's label. */
  connections(): number;
};

/**
 * Starts a forward of `threadId`'s server on `port`. Resolves once the shell
 * listens; the page can be opened at its `origin`.
 */
export async function startForward({
  link,
  bridge,
  threadId,
  port,
  prefer = port,
  onRefused,
  onLost,
}: {
  link: TunnelLink;
  bridge: ForwardBridge;
  threadId: string;
  port: number;
  /** The local port to ask for: the server's own, or the one it had before. */
  prefer?: number;
  /** The shell's listener is gone; the forward has stopped itself. */
  onLost?: () => void;
  /**
   * The computer refused a tunnel outright (`forbidden`): the port is not
   * listed for the thread right now (a server restarting on save, or gone),
   * or the tunnel was turned off. One refusal is a sample, not a verdict;
   * its owner decides whether the forward stops.
   */
  onRefused?: () => void;
}): Promise<ActiveForward> {
  const listening = await bridge.listen(prefer);
  const { forward, port: localPort } = listening;
  const origin = `http://${listening.localhost ? "localhost" : "127.0.0.1"}:${localPort}`;
  const byConn = new Map<number, Connection>();
  const byStream = new Map<number, Connection>();
  let stopped = false;

  const sendData = (connection: Connection, payload: Uint8Array) => {
    if (connection.streamId === null) return;
    link.send(
      encodeBinaryFrame({
        kind: BinaryKind.TunnelData,
        streamId: connection.streamId,
        seq: 0,
        payload,
      }),
    );
  };

  const drop = (connection: Connection, { tellDaemon }: { tellDaemon: boolean }) => {
    if (connection.closed) return;
    connection.closed = true;
    byConn.delete(connection.conn);
    if (connection.streamId !== null) {
      byStream.delete(connection.streamId);
      if (tellDaemon) link.close(connection.streamId);
    }
    void bridge.close(forward, connection.conn).catch(() => undefined);
  };

  const guard = (connection: Connection, action: () => void) => {
    try {
      action();
    } catch {
      // The connection is down; its tunnel went with it.
      drop(connection, { tellDaemon: false });
    }
  };

  /** Hands the daemon's newest credit to the shell, one call at a time. */
  const credit = (connection: Connection) => {
    if (connection.crediting || connection.closed) return;
    connection.crediting = true;
    const total = connection.credit;
    void bridge
      .credit(forward, connection.conn, total)
      .catch(() => undefined)
      .then(() => {
        connection.crediting = false;
        if (connection.credit > total) credit(connection);
      });
  };

  const ack = (connection: Connection) => {
    const streamId = connection.streamId;
    if (streamId === null || connection.written === connection.acked) return;
    connection.acked = connection.written;
    guard(connection, () =>
      link.send(
        encodeBinaryFrame({
          kind: BinaryKind.TunnelAck,
          streamId,
          seq: connection.written,
          payload: new Uint8Array(),
        }),
      ),
    );
  };

  const opened = async (connection: Connection) => {
    try {
      const streamId = await link.open(threadId, port);
      if (connection.closed || stopped) {
        link.close(streamId);
        return;
      }
      connection.streamId = streamId;
      byStream.set(streamId, connection);
      guard(connection, () => {
        link.send(
          encodeBinaryFrame({
            kind: BinaryKind.TunnelAck,
            streamId,
            seq: 0,
            payload: new Uint8Array(),
          }),
        );
        for (const bytes of connection.pending) sendData(connection, bytes);
        connection.pending = [];
        if (connection.pendingEof) sendData(connection, new Uint8Array());
      });
    } catch (error) {
      drop(connection, { tellDaemon: false });
      if (!stopped && toProtoError(error).code === "forbidden") onRefused?.();
    }
  };

  const handle = (event: ForwardEvent) => {
    if (event.kind === "opened") {
      const connection: Connection = {
        conn: event.conn,
        streamId: null,
        pending: [],
        pendingEof: false,
        written: 0,
        acked: 0,
        queued: 0,
        writes: Promise.resolve(),
        credit: 0,
        crediting: false,
        closed: false,
      };
      byConn.set(event.conn, connection);
      void opened(connection);
      return;
    }
    if (event.kind === "lost") {
      // Nothing more reaches this listener: its owner makes a new forward.
      active.stop();
      onLost?.();
      return;
    }
    const connection = byConn.get(event.conn);
    if (!connection) return;
    switch (event.kind) {
      case "data":
        if (connection.streamId === null) connection.pending.push(event.bytes);
        else guard(connection, () => sendData(connection, event.bytes));
        break;
      case "eof":
        if (connection.streamId === null) connection.pendingEof = true;
        else guard(connection, () => sendData(connection, new Uint8Array()));
        break;
      case "closed":
        drop(connection, { tellDaemon: true });
        break;
    }
  };

  const offBinary = link.onBinary((data) => {
    const frame = decodeBinaryFrame(data);
    if (!frame) return;
    if (frame.kind !== BinaryKind.TunnelData && frame.kind !== BinaryKind.TunnelAck) return;
    const connection = byStream.get(frame.streamId);
    if (!connection || connection.closed) return;
    if (frame.kind === BinaryKind.TunnelAck) {
      connection.credit = Math.max(connection.credit, frame.seq);
      credit(connection);
      return;
    }
    const payload = frame.payload;
    connection.queued += 1;
    connection.writes = connection.writes.then(async () => {
      connection.queued -= 1;
      if (connection.closed) return;
      try {
        if (payload.length === 0) {
          ack(connection);
          await bridge.eof(forward, connection.conn);
          return;
        }
        await bridge.write(forward, connection.conn, payload);
        connection.written += payload.length;
        // The last write of a burst, or a long burst's every ACK_EVERY bytes.
        if (connection.queued === 0 || connection.written - connection.acked >= ACK_EVERY) {
          ack(connection);
        }
      } catch {
        drop(connection, { tellDaemon: true });
      }
    });
  });

  const offClosed = link.onClosed((streamId) => {
    const connection = byStream.get(streamId);
    if (!connection) return;
    // Whatever the server sent reaches the page before its socket closes.
    void connection.writes.then(() => drop(connection, { tellDaemon: false }));
  });

  const offDown = link.onDown(() => {
    for (const connection of [...byConn.values()]) drop(connection, { tellDaemon: false });
  });

  const poll = async () => {
    while (!stopped) {
      let events: ForwardEvent[];
      try {
        events = await bridge.next(forward);
      } catch {
        return;
      }
      for (const event of events) handle(event);
    }
  };
  const active: ActiveForward = {
    localPort,
    origin,
    connections: () => byConn.size,
    stop() {
      if (stopped) return;
      stopped = true;
      offBinary();
      offClosed();
      offDown();
      for (const connection of [...byConn.values()]) drop(connection, { tellDaemon: true });
      void bridge.stop(forward).catch(() => undefined);
    },
  };
  void poll();
  return active;
}
