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
 *
 * The same machinery serves the desktop browser's SOCKS listeners (ADR-216,
 * [`startSocks`]): each connection there first names a loopback port, a
 * route picks the thread (and the computer's link) that lists it, and the
 * shell is told to let the page's bytes flow only once the tunnel is open.
 * One listener may carry connections to several threads of a computer.
 */

import type { ResponseBody, TunnelCloseReason } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import type {
  ForwardBridge,
  ForwardEvent,
  Listening,
  SocksBridge,
} from "@/lib/platform/portForward";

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
  /** The computer's tunnels this connection rides, once routed. */
  link: TunnelLink | null;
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

/** Where one connection's tunnel goes: a thread's server on its computer. */
export type Route = { link: TunnelLink; threadId: string; port: number };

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
  const route: Route = { link, threadId, port };
  return serve({ bridge, listening, links: [link], plain: route, onRefused, onLost });
}

/**
 * Serves a SOCKS listener of the desktop shell (ADR-216): each connection's
 * port goes to `route`, which names the thread whose list has it, or null to
 * refuse it. Resolves once the shell listens; the same listener (and port)
 * comes back for the same `key` for as long as the app runs.
 */
export async function startSocks({
  bridge,
  key,
  route,
  onLost,
}: {
  bridge: SocksBridge;
  key: string;
  route: (port: number) => Route | null;
  /** The shell's listener is gone; the listener has stopped itself. */
  onLost?: () => void;
}): Promise<ActiveForward> {
  const listening = await bridge.socks(key);
  return serve({ bridge, listening, links: [], route, answer: bridge.answer, onLost });
}

type LinkState = { byStream: Map<number, Connection>; off: () => void };

function serve({
  bridge,
  listening,
  links: initial,
  plain,
  route,
  answer,
  onRefused,
  onLost,
}: {
  bridge: ForwardBridge;
  listening: Listening;
  /** Links heard from the start (a plain forward's one computer). */
  links: TunnelLink[];
  /** A plain forward's one route, for every `opened` connection. */
  plain?: Route;
  /** A SOCKS listener's route for each `connect`. */
  route?: (port: number) => Route | null;
  answer?: (forward: number, conn: number, granted: boolean) => Promise<void>;
  onRefused?: (() => void) | undefined;
  onLost?: (() => void) | undefined;
}): ActiveForward {
  const { forward, port: localPort } = listening;
  const origin = `http://${listening.localhost ? "localhost" : "127.0.0.1"}:${localPort}`;
  const byConn = new Map<number, Connection>();
  const links = new Map<TunnelLink, LinkState>();
  let stopped = false;

  const sendData = (connection: Connection, payload: Uint8Array) => {
    if (connection.streamId === null || !connection.link) return;
    connection.link.send(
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
    if (connection.streamId !== null && connection.link) {
      links.get(connection.link)?.byStream.delete(connection.streamId);
      if (tellDaemon) connection.link.close(connection.streamId);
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
    const link = connection.link;
    if (streamId === null || !link || connection.written === connection.acked) return;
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

  /** Hears one computer's tunnels; once per link. */
  const hear = (link: TunnelLink): LinkState => {
    const known = links.get(link);
    if (known) return known;
    const byStream = new Map<number, Connection>();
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
      for (const connection of [...byConn.values()]) {
        if (connection.link === link) drop(connection, { tellDaemon: false });
      }
    });
    const state: LinkState = {
      byStream,
      off: () => {
        offBinary();
        offClosed();
        offDown();
      },
    };
    links.set(link, state);
    return state;
  };
  for (const link of initial) hear(link);

  /** Opens the connection's tunnel, then lets its bytes flow both ways. */
  const opened = async (connection: Connection, to: Route) => {
    connection.link = to.link;
    const state = hear(to.link);
    let streamId: number;
    try {
      streamId = await to.link.open(to.threadId, to.port);
    } catch (error) {
      // A SOCKS client hears the refusal before its socket closes: closed
      // first, the browser would read an end instead of a reply.
      if (answer) await answer(forward, connection.conn, false).catch(() => undefined);
      drop(connection, { tellDaemon: false });
      if (!stopped && toProtoError(error).code === "forbidden") onRefused?.();
      return;
    }
    if (connection.closed || stopped) {
      to.link.close(streamId);
      return;
    }
    connection.streamId = streamId;
    state.byStream.set(streamId, connection);
    if (answer) {
      // The page's bytes flow once the shell has told it the tunnel is open,
      // and the daemon's only after the ack below.
      try {
        await answer(forward, connection.conn, true);
      } catch {
        drop(connection, { tellDaemon: true });
        return;
      }
      if (connection.closed) return;
    }
    guard(connection, () => {
      to.link.send(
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
  };

  const fresh = (conn: number): Connection => ({
    conn,
    link: null,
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
  });

  const handle = (event: ForwardEvent) => {
    if (event.kind === "opened" || event.kind === "connect") {
      const to = event.kind === "opened" ? plain : (route?.(event.port) ?? null);
      if (!to) {
        // Not listed (or a plain forward's connect, or a SOCKS opened).
        if (event.kind === "connect" && answer) {
          void answer(forward, event.conn, false).catch(() => undefined);
        } else {
          void bridge.close(forward, event.conn).catch(() => undefined);
        }
        return;
      }
      const connection = fresh(event.conn);
      byConn.set(event.conn, connection);
      void opened(connection, to);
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
      for (const state of links.values()) state.off();
      for (const connection of [...byConn.values()]) drop(connection, { tellDaemon: true });
      void bridge.stop(forward).catch(() => undefined);
    },
  };
  void poll();
  return active;
}
