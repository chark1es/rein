import { clientProto, ReinRequestError } from "./errors";
import type { Transport, TransportHandlers } from "./types";

/**
 * How long a socket may stay `CONNECTING`. A browser can leave one to an
 * address that never answers connecting for minutes, with no event, and the
 * client's retry only starts once this attempt ends.
 */
export const WS_OPEN_TIMEOUT_MS = 8_000;

/**
 * One browser WebSocket attempt.
 *
 * Auth is offered as subprotocols (`rein.v1`, `bearer`, `<token>`) because a
 * custom header is impossible from a browser WebSocket. Tokens that cannot be
 * a WebSocket protocol token (spaces, separators, non-ASCII) fall back to the
 * `?token=` query parameter.
 */
export class WebSocketTransport implements Transport {
  readonly kind = "websocket" as const;
  private socket: WebSocket | null = null;
  private closedByUs = false;
  private openTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(
    private readonly url: string,
    private readonly token: string | null,
  ) {}

  connect(handlers: TransportHandlers): void {
    this.closedByUs = false;

    const protocols = ["rein.v1"];
    let url = this.url;

    if (this.token) {
      if (isProtocolToken(this.token)) {
        protocols.push("bearer", this.token);
      } else {
        const separator = url.includes("?") ? "&" : "?";
        url = `${url}${separator}token=${encodeURIComponent(this.token)}`;
      }
    }

    let socket: WebSocket;
    try {
      socket = new WebSocket(url, protocols);
    } catch (error) {
      handlers.onError({
        kind: "urlRejected",
        message: error instanceof Error ? error.message : undefined,
      });
      handlers.onClose({
        code: 1006,
        reason: "",
        wasClean: false,
      });
      return;
    }

    this.socket = socket;
    socket.binaryType = "arraybuffer";

    this.openTimer = setTimeout(() => {
      this.openTimer = null;
      if (this.closedByUs || this.socket !== socket) return;
      // Reported here: `close()` silences the socket's own events.
      this.close();
      handlers.onError({ kind: "noAnswer" });
      handlers.onClose({ code: 1006, reason: "", wasClean: false });
    }, WS_OPEN_TIMEOUT_MS);

    socket.onopen = () => {
      if (this.closedByUs) return;
      this.clearOpenTimer();
      handlers.onOpen();
    };
    socket.onmessage = (message) => {
      if (typeof message.data === "string") {
        handlers.onMessage(message.data);
      } else if (message.data instanceof ArrayBuffer) {
        handlers.onBinary?.(message.data);
      } else if (message.data instanceof Blob) {
        void message.data.arrayBuffer().then((buffer) => handlers.onBinary?.(buffer));
      }
    };
    socket.onerror = () => {
      if (this.closedByUs) return;
      handlers.onError({ kind: "noAnswer" });
    };
    socket.onclose = (event) => {
      this.clearOpenTimer();
      if (this.closedByUs) return;
      handlers.onClose({
        code: event.code,
        reason: event.reason,
        wasClean: event.wasClean,
      });
    };
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (this.socket?.readyState !== WebSocket.OPEN) {
      throw new ReinRequestError(clientProto("internal", "socketClosed"));
    }
    this.socket.send(data);
  }

  close(): void {
    this.closedByUs = true;
    this.clearOpenTimer();
    if (this.socket && this.socket.readyState <= WebSocket.OPEN) {
      this.socket.close(1000, "client closed");
    }
    this.socket = null;
  }

  private clearOpenTimer(): void {
    if (this.openTimer !== null) clearTimeout(this.openTimer);
    this.openTimer = null;
  }
}

/** RFC 6455 token grammar, bounded so a header stays sane. */
export function isProtocolToken(value: string): boolean {
  return value.length > 0 && value.length <= 123 && /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(value);
}
