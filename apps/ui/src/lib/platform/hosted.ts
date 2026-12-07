/**
 * The hosted web app (ADR-098): this bundle served by a relay at `/app/`.
 *
 * `apps/web` builds it with `VITE_REIN_WEB_HOSTED=1`. Every other build (the
 * desktop and phone shells, `vite dev`, the website's `/demo/`) leaves the
 * flag unset and behaves as before. The page is always a plain browser tab:
 * a Tauri shell that somehow loaded this bundle is still a shell.
 *
 * What "hosted" changes:
 * - the relay is the page's own origin, the one that served it, and the only
 *   one it signs in to: a link to another relay sends the person to that
 *   relay's own web app;
 * - there is no daemon on this computer to start, update or sign in;
 * - the browser's own shortcuts win, so a few bindings move (keybindings);
 * - the relay's policy lets the app open only `wss:` sockets (and its own
 *   origin), so a direct LAN/Tailscale pairing link that offers a plain
 *   `ws://` socket, loopback included, is refused: there is no daemon on
 *   this computer to dial, and the policy would block the socket anyway.
 */
import { tauriInternals } from "./tauri";

/** Whether this page is the hosted web app in a browser tab. */
export function isHostedWeb(): boolean {
  return import.meta.env.VITE_REIN_WEB_HOSTED === "1" && tauriInternals() === null;
}

/** The relay that served the hosted app, or null for every other build. */
export function hostedRelayUrl(): string | null {
  if (typeof window === "undefined" || !isHostedWeb()) return null;
  return window.location.origin;
}

/**
 * `raw` as a relay URL: an `http:` or `https:` URL, or null for anything else
 * (`mailto:`, `javascript:`, `data:`, `rein:`, garbage). Never throws.
 */
function relayAddress(raw: string | null | undefined): URL | null {
  if (!raw) return null;
  try {
    const url = new URL(raw);
    return url.protocol === "http:" || url.protocol === "https:" ? url : null;
  } catch {
    return null;
  }
}

/**
 * The web app of the relay at `relayUrl`, when the hosted app is asked to use
 * a relay other than the one that served it; null when it is this relay, the
 * value is not an `http:`/`https:` URL, or this is not the hosted app. The
 * hosted app signs in only to its own relay: the identity provider and the
 * other relay list only that relay's own callback, so a sign-in elsewhere
 * could never finish. Never throws.
 */
export function otherRelayApp(relayUrl: string | null | undefined): string | null {
  const own = hostedRelayUrl();
  if (own === null) return null;
  const url = relayAddress(relayUrl);
  if (url === null || url.origin === own) return null;
  try {
    return new URL(import.meta.env.BASE_URL ?? "/", url.origin).toString();
  } catch {
    return null;
  }
}

/**
 * Whether the hosted app keeps its own relay rather than take `relayUrl`:
 * true for anything but an `http:`/`https:` URL on the relay that served
 * it. False for every other build, which keeps its relay chooser.
 */
export function hostedKeepsOwnRelay(relayUrl: string | null | undefined): boolean {
  const own = hostedRelayUrl();
  if (own === null) return false;
  return relayAddress(relayUrl)?.origin !== own;
}

/**
 * Whether the hosted app could never open `socketUrl`. The relay serves it
 * with `connect-src 'self' wss:` (ADR-098), so every plain `ws://` socket is
 * blocked before it dials, loopback included, whatever the page's own
 * scheme; the hosted app has no daemon on this computer to reach anyway.
 * False for every other build.
 */
export function hostedPageCannotOpen(socketUrl: string): boolean {
  if (typeof window === "undefined" || !isHostedWeb()) return false;
  let url: URL;
  try {
    url = new URL(socketUrl);
  } catch {
    return false;
  }
  return url.protocol === "ws:";
}

/**
 * Whether the hosted app could open a socket to a direct endpoint written as
 * a pairing carries it (`host:port`, `ws(s)://…` or `http(s)://…`): only an
 * endpoint the transport dials as `wss:` (ADR-098). Mirrors the scheme
 * choice of `normalizeSecureUrl`, which treats a bare `host:port` as `ws:`.
 */
function opensFromHostedPage(endpoint: string): boolean {
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(endpoint.trim())?.[1]?.toLowerCase();
  return scheme === "wss" || scheme === "https";
}

/** The `e` endpoint of a direct `rein://pair?e=&d=&p=` URI, or null. */
function pairingEndpoint(uri: string): string | null {
  const query = uri.trim().split("?").slice(1).join("?");
  let endpoint: string | null = null;
  for (const field of query.split("&")) {
    const split = field.indexOf("=");
    if (split < 0 || field.slice(0, split) !== "e") continue;
    try {
      // The decoder keeps the last `e`; so does this.
      endpoint = decodeURIComponent(field.slice(split + 1));
    } catch {
      return null;
    }
  }
  return endpoint;
}

/**
 * Whether the hosted app refuses a direct pairing URI before it is stored or
 * selected: true when the endpoint the browser would dial is not `wss:`
 * (every plain `ws://` socket, loopback included, and a bare `host:port`),
 * or when the URI names no endpoint at all. The relay's `connect-src 'self'
 * wss:` would block that socket, and the pairing has no other path the
 * browser dials. False for every other build. Never throws.
 */
export function hostedRefusesPairing(uri: string): boolean {
  if (typeof window === "undefined" || !isHostedWeb()) return false;
  const endpoint = pairingEndpoint(uri);
  return endpoint === null || !opensFromHostedPage(endpoint);
}

/**
 * Whether the hosted app drops a direct pairing it saved (a pending pairing
 * or a pin, as JSON with `endpoint` and `relay`): true when neither its
 * direct endpoint nor its relay standby is a socket the page can open, so
 * keeping it would only select a computer it can never reach. A record it
 * cannot read is left alone. False for every other build.
 */
export function hostedRefusesSavedPairing(json: string): boolean {
  if (typeof window === "undefined" || !isHostedWeb()) return false;
  let record: unknown;
  try {
    record = JSON.parse(json);
  } catch {
    return false;
  }
  if (typeof record !== "object" || record === null) return false;
  const { endpoint, relay } = record as { endpoint?: unknown; relay?: unknown };
  if (typeof endpoint !== "string") return false;
  if (opensFromHostedPage(endpoint)) return false;
  return !(typeof relay === "string" && relay !== "" && opensFromHostedPage(relay));
}

/**
 * Whether the hosted app refuses a daemon access token (`?token=`, the local
 * daemon bootstrap) because of the daemon it would be used with: `daemonUrl`
 * is the page's `?daemon=`, and without one the client dials the loopback
 * `ws://` default. Only a `wss:` daemon can be opened. False for every other
 * build.
 */
export function hostedRefusesDaemon(daemonUrl: string | null): boolean {
  if (typeof window === "undefined" || !isHostedWeb()) return false;
  if (!daemonUrl) return true;
  try {
    return new URL(daemonUrl).protocol !== "wss:";
  } catch {
    return true;
  }
}
