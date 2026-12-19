/**
 * The plaintext daemon bootstrap (`?daemon=` and `?token=`) in a browser tab
 * (ADR-230).
 *
 * A page that runs this UI in an ordinary browser tab (`vite preview`, a
 * self-hosted copy, the e2e harness) can be linked to by any web page, chat
 * or email. Before ADR-230 such a link wrote its `?token=` over the saved one
 * and its `?daemon=` chose the daemon outright, in plain text, and stayed in
 * the address bar for every reload: a crafted link could send the person's
 * prompts to someone else's daemon.
 *
 * So in a browser tab the address bar never chooses the daemon. Boot strips
 * both values (`ingestBootSecrets`) and hands them here once. A link that
 * changes nothing (the daemon and token this browser already uses) is just
 * taken off the address bar. Any other is offered on Add a computer, naming
 * the daemon's address and warning when it is plain `ws://` off this
 * computer, and only the person's yes saves it, as the `rein.pairing`
 * record `{ daemon, token }` that boot reads from then on. With no link and
 * nothing saved, the tab uses the default loopback daemon as before.
 *
 * The desktop and phone shells are not browser tabs: the shell itself writes
 * their boot URL (the desktop's `?daemon=…&token=…&wsl_primary=…`, ADR-220;
 * the phone's `commitPairing`), and no outside page can open their origin.
 * They keep reading it as before (`addressBarIsTrusted`). The hosted web app
 * (ADR-098) drops both values unread.
 */

import { i18n } from "@/lib/i18n";
import { withBase } from "@/lib/router";
import { LinkError } from "./pairingUrl";
import { deleteSecret, peekSecret, setSecret } from "./secrets";

/** The daemon a browser tab uses when nothing chose another one. */
export const DEFAULT_WS_URL = "ws://127.0.0.1:47800/ws";

const TOKEN_KEY = "rein.token";
const DAEMON_PAIRING_KEY = "rein.pairing";

/** Every `?daemon=` and `?token=` value a browser tab was opened with. */
export type BootDaemonLink = { daemons: string[]; tokens: string[] };

/** What a browser tab uses now: the saved daemon (or the default) and token. */
export type BrowserDaemon = { daemon: string; token: string | null; saved: boolean };

export type DaemonLinkOffer = {
  kind: "daemon";
  /** A name for this offer with no secret in it: the address and what changes. */
  raw: string;
  /** The daemon's WebSocket URL, normalised. */
  daemon: string;
  /** `host:port` of {@link daemon}, as the card's title names it. */
  host: string;
  /** The token the link carries, or null. Held in memory only, never shown. */
  token: string | null;
  /** True when the daemon is the one in use and only the token changes. */
  tokenOnly: boolean;
  /** The daemon this browser uses now, as `host:port`. */
  current: string;
  /** Plain `ws://` to a host that is not this computer. */
  plaintextRemote: boolean;
};

export type DaemonLinkDecision = { kind: "none" } | { kind: "same" } | DaemonLinkOffer;

/**
 * A daemon address a browser tab may dial: an absolute `ws://` or `wss://`
 * URL with no user name, password or fragment, normalised. Null otherwise.
 * A user name would let `ws://127.0.0.1@evil.example/ws` read as loopback.
 */
export function normaliseDaemonAddress(value: string): string | null {
  try {
    const url = new URL(value);
    if (url.protocol !== "ws:" && url.protocol !== "wss:") return null;
    if (url.username || url.password || url.hash || !url.hostname) return null;
    return url.toString();
  } catch {
    return null;
  }
}

/** Whether `url` is a `ws://` or `wss://` address on this computer's loopback. */
function isLoopbackHost(url: URL): boolean {
  const host = url.hostname.replace(/^\[|\]$/g, "");
  return host === "localhost" || host === "::1" || /^127(\.\d{1,3}){3}$/.test(host);
}

function hostOf(address: string): string {
  try {
    return new URL(address).host || address;
  } catch {
    return address;
  }
}

/**
 * The daemon record a browser tab saved on a yes, or null. A record whose
 * address is not dialable is ignored, so the tab falls back to the default.
 */
function savedRecord(): { daemon: string; token: string | null } | null {
  const raw = peekSecret(DAEMON_PAIRING_KEY);
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) return null;
    const record = parsed as Record<string, unknown>;
    if (typeof record.daemon !== "string") return null;
    const daemon = normaliseDaemonAddress(record.daemon);
    if (daemon === null) return null;
    const token = typeof record.token === "string" && record.token ? record.token : null;
    return { daemon, token };
  } catch {
    return null;
  }
}

/**
 * The daemon and token a browser tab uses: the record saved on a yes, else
 * the default loopback daemon with the saved token (what every earlier build
 * used). Never anything from the address bar.
 */
export function browserDaemon(): BrowserDaemon {
  const record = savedRecord();
  const token = peekSecret(TOKEN_KEY);
  if (record) return { daemon: record.daemon, token, saved: true };
  return { daemon: DEFAULT_WS_URL, token, saved: false };
}

/** One value of a boot parameter, or null; more than one refuses the link. */
function single(values: string[]): string | null {
  const present = values.filter((value) => value !== "");
  if (values.length > 1) {
    throw new LinkError(() => i18n.t("shell:pairingLinkErrors.daemonLinkRepeated"));
  }
  return present[0] ?? null;
}

/**
 * Measures a browser tab's `?daemon=` / `?token=` link against what the tab
 * uses now. `none`: the link had neither. `same`: it changes nothing. Else
 * the offer to put in front of the person. Throws a worded error for a link
 * that names a parameter twice or a daemon that cannot be dialed.
 *
 * A link with no `?daemon=` is a token for the daemon in use. A link to
 * another daemon carries only its own token, never the saved one: the saved
 * token belongs to the daemon in use, and handing it to another would give
 * that daemon the key to this one.
 */
export function readBrowserDaemonLink(
  link: BootDaemonLink,
  current: BrowserDaemon = browserDaemon(),
): DaemonLinkDecision {
  if (link.daemons.length === 0 && link.tokens.length === 0) return { kind: "none" };
  const daemonValue = single(link.daemons);
  const token = single(link.tokens);
  if (daemonValue === null && token === null) return { kind: "none" };
  let daemon = current.daemon;
  if (daemonValue !== null) {
    const normalised = normaliseDaemonAddress(daemonValue);
    if (normalised === null) {
      throw new LinkError(() => i18n.t("shell:pairingLinkErrors.daemonLinkBadAddress"));
    }
    daemon = normalised;
  }
  const sameDaemon = daemon === current.daemon;
  if (sameDaemon && (token === null || token === current.token)) return { kind: "same" };
  const url = new URL(daemon);
  return {
    kind: "daemon",
    raw: `daemon:${daemon}${token === null ? "" : "#token"}`,
    daemon,
    host: hostOf(daemon),
    token,
    tokenOnly: sameDaemon,
    current: hostOf(current.daemon),
    plaintextRemote: url.protocol === "ws:" && !isLoopbackHost(url),
  };
}

/**
 * Starts the page again on the inbox, keeping its other parameters: every
 * connection then starts on the daemon just saved.
 */
function restartOnInbox(): void {
  window.location.replace(`${withBase("/")}${window.location.search}`);
}

/**
 * The person said yes to a daemon offer: saves the daemon and its token as
 * this browser's own, then starts the page again on it. The address bar
 * already holds neither value.
 */
export async function acceptDaemonLink(
  offer: DaemonLinkOffer,
  reload: () => void = restartOnInbox,
): Promise<void> {
  if (offer.token === null) await deleteSecret(TOKEN_KEY);
  else await setSecret(TOKEN_KEY, offer.token);
  await setSecret(DAEMON_PAIRING_KEY, JSON.stringify({ daemon: offer.daemon, token: offer.token }));
  reload();
}
