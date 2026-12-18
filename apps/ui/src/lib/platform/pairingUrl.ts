/**
 * Recognition of `rein://` links, without touching the DOM.
 *
 * Three link shapes share the scheme:
 *
 * - `rein://connect?daemon=…&token=…` — a local daemon plus its access token;
 * - `rein://pair?c=…&m=…` — an rein-connect pairing through the relay;
 * - `rein://pair?e=…&d=…&p=…` — a direct LAN/tailnet pairing (`CreateDirectPairing`).
 *
 * The pure classifier lives here so the parser can be tested in Node and so
 * the platform adapter stays the only place that stores secrets or dispatches
 * events.
 */

import { isPairScope, orderedScopes } from "@/features/remote/pairingScopes";
import type { PairScope } from "@/gen";
import { i18n } from "@/lib/i18n";
import { isAppProtocol } from "@/lib/legacy";

/**
 * A link that cannot be used, with its words as a function: the message is
 * worded now, and {@link linkErrorText} words it again later, so a link read
 * before the locale loaded is reported once it has, in the person's language.
 */
export class LinkError extends Error {
  constructor(readonly words: () => string) {
    super(words());
    this.name = "LinkError";
  }
}

/** The words for a link failure, in the language loaded now. */
export function linkErrorText(error: unknown): string {
  if (error instanceof LinkError) return error.words();
  return error instanceof Error ? error.message : String(error);
}

export type PairingTarget =
  | { kind: "connect"; raw: string }
  | { kind: "direct"; raw: string }
  | { kind: "oidc"; detail: Record<string, string> }
  | { kind: "daemon"; daemon: string; token: string };

const TARGETS = ["connect", "pair", "oidc", "callback"];

function targetOf(url: URL): string {
  return (url.hostname || url.pathname.replace(/^\/+/, "")).toLowerCase();
}

/** `e` (endpoint), `d` (daemon key) and `p` (one-time PSK) make a direct QR. */
export function isDirectPairingParams(params: URLSearchParams): boolean {
  return Boolean(params.get("e") && params.get("d") && params.get("p"));
}

/** Whether a whole link is a direct QR, so a paste field can route it. */
export function isDirectPairingUrl(raw: string): boolean {
  try {
    const url = new URL(raw);
    return (
      isAppProtocol(url.protocol) &&
      targetOf(url) === "pair" &&
      isDirectPairingParams(url.searchParams)
    );
  } catch {
    return false;
  }
}

/**
 * Classifies one link.
 *
 * Returns `null` for URLs that are not rein links, and throws when a link
 * claims to carry a daemon token but does not. The caller decides how to
 * consume each kind.
 */
export function parsePairingUrl(raw: string): PairingTarget | null {
  const url = new URL(raw);
  if (!isAppProtocol(url.protocol)) return null;
  const target = targetOf(url);
  if (!TARGETS.includes(target)) return null;

  if (target === "oidc" || target === "callback") {
    // The platform has no auth screen of its own; hand the callback to the UI
    // without touching the daemon connection.
    return { kind: "oidc", detail: Object.fromEntries(url.searchParams.entries()) };
  }

  // A connect pairing QR names the relay, machine and daemon Noise key; it
  // carries no daemon token, so handle it before the local pairing shapes.
  if (target === "pair" && url.searchParams.get("c") && url.searchParams.get("m")) {
    return { kind: "connect", raw };
  }

  if (target === "pair" && isDirectPairingParams(url.searchParams)) {
    return { kind: "direct", raw };
  }

  const daemon = url.searchParams.get("daemon");
  const token = url.searchParams.get("token");
  if (!daemon || !token) {
    throw new LinkError(() => i18n.t("shell:pairingErrors.missingDaemonOrToken"));
  }
  return { kind: "daemon", daemon, token };
}

/** Base64url (unpadded) to hex, for the Noise configuration. */
export function base64UrlToHex(value: string): string {
  const normalised = value.replace(/-/g, "+").replace(/_/g, "/");
  const padded = normalised.padEnd(Math.ceil(normalised.length / 4) * 4, "=");
  const binary = atob(padded);
  let hex = "";
  for (let index = 0; index < binary.length; index += 1) {
    hex += binary.charCodeAt(index).toString(16).padStart(2, "0");
  }
  return hex;
}

export type ConnectPairingPayload = {
  connectUrl: string;
  machineId: string;
  daemonNoiseKey: string;
  expiresAt: number;
  /** What the host says it will grant. Display only; connect enforces. */
  scopes: PairScope[];
  raw: string;
};

/** A daemon's X25519 Noise key: 32 bytes, 64 hex digits. */
const NOISE_KEY_HEX = /^[0-9a-f]{64}$/;

/** The daemon key in a pairing QR, or null when it is not a whole key. */
function pairingNoiseKey(key: string): string | null {
  try {
    const hex = base64UrlToHex(key);
    return NOISE_KEY_HEX.test(hex) ? hex : null;
  } catch {
    return null;
  }
}

/**
 * Parses `rein://pair?c=...&m=...&k=...&s=...&e=...`, the one decoder for a
 * rein-connect pairing link. A link it returns null for is never claimed or
 * offered: a truncated daemon key would only produce a code that cannot match.
 * Whether the link has expired is the caller's check (`expiresAt`, 0 for none).
 */
export function parseConnectPairing(raw: string): ConnectPairingPayload | null {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (!isAppProtocol(url.protocol) || url.hostname !== "pair") return null;
  const connectUrl = url.searchParams.get("c");
  const machineId = url.searchParams.get("m");
  const key = url.searchParams.get("k");
  const expires = Number(url.searchParams.get("e") ?? "0");
  if (!connectUrl || !machineId || !key || !/^https?:\/\//i.test(connectUrl)) return null;
  const daemonNoiseKey = pairingNoiseKey(key);
  if (!daemonNoiseKey) return null;
  return {
    connectUrl,
    machineId,
    daemonNoiseKey,
    expiresAt: expires * 1_000,
    scopes: orderedScopes((url.searchParams.get("p") ?? "").split(",").filter(isPairScope)),
    raw,
  };
}

/** Whether a rein-connect pairing link has passed the time it names. */
export function connectPairingExpired(payload: ConnectPairingPayload, now = Date.now()): boolean {
  return payload.expiresAt > 0 && payload.expiresAt < now;
}
