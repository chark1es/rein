/**
 * Binds an app's bridge to the one document it was built for (ADR-149),
 * after T3 Code's `attachMcpAppDocumentLink`.
 *
 * The frame's window outlives its document: the app can navigate it, or write
 * another document over itself with `document.open()`, and the window stays
 * the same. So the host never answers the window and never trusts it alone.
 * The document's trusted bootstrap (`document.ts`) hands over a private
 * `MessagePort` with a proof only that document knew. From then on:
 * - the host posts only over that port;
 * - a message from the window is acted on only after the port confirms that
 *   the bound document is still the live one (a liveness probe);
 * - a later load of the frame, or the port reporting that its page went
 *   away, stops the link for good.
 *
 * Nothing here touches React; the frame wires it up and tests drive it with a
 * stand-in frame.
 */
import { APP_DOCUMENT_MESSAGE } from "./document";

/** The hosted web app's loader asks for the document it writes over itself. */
export const PREVIEW_LOADER_REQUEST = "rein:preview-loader";

/** Messages waiting for their liveness answer, at most. */
const MAX_UNCONFIRMED = 256;

export type LinkStop = "missing" | "navigated";

/** The part of an iframe the link uses. */
export type LinkFrame = {
  readonly contentWindow: Window | null;
  addEventListener(type: "load", listener: () => void): void;
  removeEventListener(type: "load", listener: () => void): void;
};

export type AppDocumentLinkOptions = {
  /** The proof baked into this document's bootstrap. */
  proof: string;
  /**
   * How many times the frame loads before the app's document is complete:
   * 1, or 2 behind the hosted loader page (the loader, then the app it
   * writes). Any later load is a navigation.
   */
  loads: 1 | 2;
  /** How long the bootstrap may take to hand over its port. */
  timeoutMs: number;
  /** One confirmed message from the bound document. */
  deliver(data: unknown): void;
  /** The bootstrap handed over its port: the app's scripts run. */
  onReady(): void;
  /** The link stopped: no port came (`missing`) or the document left. */
  onStop(reason: LinkStop): void;
  /** The hosted loader asked for the document (only with `loads: 2`). */
  onLoaderRequest?(source: Window): void;
  /** The window to listen on; tests pass their own. */
  host?: Pick<Window, "addEventListener" | "removeEventListener" | "location">;
};

export type AppDocumentLink = {
  /** Posts one message to the bound document, and nowhere else. */
  post(message: unknown): void;
  /** Stops listening and closes the port. */
  dispose(): void;
  /** Whether the link still carries messages. */
  live(): boolean;
};

export function attachAppDocumentLink(
  frame: LinkFrame,
  options: AppDocumentLinkOptions,
): AppDocumentLink {
  const host = options.host ?? window;
  let port: MessagePort | undefined;
  let disposed = false;
  let loads = 0;
  let loaderAnswered = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let nextProbe = 0;
  const unconfirmed = new Map<number, unknown>();

  const dispose = () => {
    if (disposed) return;
    disposed = true;
    clearTimeout(timer);
    host.removeEventListener("message", receive as EventListener);
    frame.removeEventListener("load", onLoad);
    if (port !== undefined) {
      port.onmessage = null;
      port.close();
      port = undefined;
    }
    unconfirmed.clear();
  };
  const stop = (reason: LinkStop) => {
    if (disposed) return;
    dispose();
    options.onStop(reason);
  };

  function receive(event: MessageEvent) {
    const source = frame.contentWindow;
    if (disposed || event.source === null || source === null || event.source !== source) return;
    const data = event.data as { type?: unknown; proof?: unknown } | null;
    if (port === undefined) {
      if (
        options.loads === 2 &&
        !loaderAnswered &&
        data?.type === PREVIEW_LOADER_REQUEST &&
        event.ports.length === 0
      ) {
        loaderAnswered = true;
        options.onLoaderRequest?.(source);
        return;
      }
      const candidate = event.ports[0];
      if (
        data?.type !== APP_DOCUMENT_MESSAGE ||
        data.proof !== options.proof ||
        event.ports.length !== 1 ||
        candidate === undefined
      ) {
        for (const transferred of event.ports) transferred.close();
        stop("missing");
        return;
      }
      clearTimeout(timer);
      port = candidate;
      port.onmessage = (reply: MessageEvent) => {
        if (disposed) return;
        const answer = reply.data as { closed?: unknown; alive?: unknown } | null;
        if (answer?.closed === true) {
          stop("navigated");
          return;
        }
        const probe = answer?.alive;
        if (typeof probe !== "number" || !unconfirmed.has(probe)) return;
        const message = unconfirmed.get(probe);
        unconfirmed.delete(probe);
        options.deliver(message);
      };
      options.onReady();
      return;
    }
    // Transferred ports from the app are never kept.
    for (const transferred of event.ports) transferred.close();
    if (unconfirmed.size >= MAX_UNCONFIRMED) return;
    unconfirmed.set(nextProbe, event.data);
    port.postMessage({ alive: nextProbe });
    nextProbe += 1;
  }

  function onLoad() {
    if (disposed) return;
    loads += 1;
    if (loads > options.loads) {
      stop(port === undefined ? "missing" : "navigated");
      return;
    }
    // The handshake and the load can come in either order.
    if (port === undefined && timer === undefined) {
      timer = setTimeout(() => stop("missing"), options.timeoutMs);
    }
  }

  host.addEventListener("message", receive as EventListener);
  frame.addEventListener("load", onLoad);
  return {
    post(message) {
      if (disposed || port === undefined) return;
      port.postMessage({ message, origin: host.location.origin });
    },
    dispose,
    live: () => !disposed && port !== undefined,
  };
}
