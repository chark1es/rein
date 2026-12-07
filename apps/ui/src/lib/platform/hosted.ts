/**
 * The hosted web app (ADR-098): this bundle served by a relay at `/app/`.
 *
 * `apps/web` builds it with `VITE_REIN_WEB_HOSTED=1`. Every other build (the
 * desktop and phone shells, `vite dev`, the website's `/demo/`) leaves the
 * flag unset and behaves as before. The page is always a plain browser tab:
 * a Tauri shell that somehow loaded this bundle is still a shell.
 *
 * What "hosted" changes:
 * - the relay is the page's own origin, the one that served it;
 * - there is no daemon on this computer to start, update or sign in;
 * - the browser's own shortcuts win, so a few bindings move (keybindings).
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
