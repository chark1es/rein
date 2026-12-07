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
 * The web app of the relay at `relayUrl`, when the hosted app is asked to use
 * a relay other than the one that served it; null when it is this relay, the
 * value is not a URL, or this is not the hosted app. The hosted app signs in
 * only to its own relay: the identity provider and the other relay list only
 * that relay's own callback, so a sign-in elsewhere could never finish.
 */
export function otherRelayApp(relayUrl: string | null | undefined): string | null {
  const own = hostedRelayUrl();
  if (own === null || !relayUrl) return null;
  let url: URL;
  try {
    url = new URL(relayUrl);
  } catch {
    return null;
  }
  if (url.origin === own) return null;
  return new URL(import.meta.env.BASE_URL ?? "/", url.origin).toString();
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
