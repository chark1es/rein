/**
 * How the transport reads a direct endpoint, as plain functions with no
 * imports, so the hosted app's pairing gate (`lib/platform/hosted.ts`, read
 * by the secret store before anything else loads) checks an endpoint exactly
 * as the transport will dial it. `secure.ts` re-exports both.
 */

/**
 * Accepts the pairing payload's `host:port`, a `ws(s)://` URL or an
 * `http(s)://` URL and returns the `/secure` WebSocket endpoint.
 */
export function normalizeSecureUrl(endpoint: string): string {
  const trimmed = endpoint.trim();
  const withScheme = /^(wss?|https?):\/\//i.test(trimmed) ? trimmed : `ws://${trimmed}`;
  const url = new URL(withScheme);
  if (url.protocol === "http:") url.protocol = "ws:";
  if (url.protocol === "https:") url.protocol = "wss:";
  if (url.pathname === "/" || url.pathname === "") {
    url.pathname = "/secure";
  }
  return url.toString();
}

/**
 * The `/secure` WebSocket URL for a pairing's endpoint, normalised exactly as
 * the transport dials it (`normalizeSecureUrl`). Throws for an endpoint it
 * could never dial: one that is not a URL, names another scheme, has no host,
 * carries credentials, or has a fragment (a WebSocket URL cannot have one,
 * not even an empty `#`). The Rust decoder only checks that the endpoint is
 * not empty.
 */
export function directEndpointUrl(endpoint: string): string {
  const trimmed = endpoint.trim();
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(trimmed)?.[1]?.toLowerCase();
  // i18n-ignore-next-line: the decoder's own error, which the app never shows
  const refuse = () => new Error("the pairing endpoint is not a reachable address");
  if (scheme !== undefined && !["ws", "wss", "http", "https"].includes(scheme)) throw refuse();
  let url: URL;
  try {
    url = new URL(normalizeSecureUrl(trimmed));
  } catch {
    throw refuse();
  }
  if (url.protocol !== "ws:" && url.protocol !== "wss:") throw refuse();
  if (url.hostname === "" || url.username !== "" || url.password !== "") throw refuse();
  // `hash` is empty for a bare `#`, which still names a fragment.
  if (url.href.includes("#")) throw refuse();
  return url.toString();
}
