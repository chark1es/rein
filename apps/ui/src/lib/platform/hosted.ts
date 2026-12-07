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
