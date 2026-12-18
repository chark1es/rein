/**
 * Deep links that arrive before React mounts its listeners.
 *
 * A cold-start `rein://` intent is consumed by the platform adapter at module
 * import, which is earlier than `initializeRemote()` runs. Keeping the payload
 * in memory (never `sessionStorage`) means an OIDC authorization code cannot
 * be read back by another tab or an origin script. Pairing links are not kept
 * here: they wait for the person's answer in `linkOffer.ts` (ADR-230).
 */

let pendingOidc: Record<string, string> | null = null;

export function rememberOidcCallback(detail: Record<string, string>): void {
  pendingOidc = detail;
}

export function takeOidcCallback(): Record<string, string> | null {
  const detail = pendingOidc;
  pendingOidc = null;
  return detail;
}
