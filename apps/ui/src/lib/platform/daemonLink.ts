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

import { clearActiveRemote, readActiveRemote } from "@/features/remote/active";
import { directComputerInUse, forgetDirectPairing, hasStoredSecurity } from "@/lib/client/secure";
import { i18n } from "@/lib/i18n";
import { withBase } from "@/lib/router";
import { isLeftOver } from "@/lib/store/cache/instance";
import { LinkError } from "./pairingUrl";
import { deleteSecret, peekSecret, setSecret } from "./secrets";

/** The daemon a browser tab uses when nothing chose another one. */
export const DEFAULT_WS_URL = "ws://127.0.0.1:47800/ws";

const TOKEN_KEY = "rein.token";
const DAEMON_PAIRING_KEY = "rein.pairing";
const PAIRING_URI_KEY = "rein.secure.pairing-uri";

/** Every `?daemon=` and `?token=` value a browser tab was opened with. */
export type BootDaemonLink = { daemons: string[]; tokens: string[] };

/**
 * What boot dials in front of a browser tab's plaintext daemon, which a yes
 * to a daemon link has to give way to: a rein-connect computer in front, and
 * a direct pairing, which selects the encrypted transport. Either one wins
 * over the plaintext daemon at boot (`readBootConfig`).
 */
export type WayIn = {
  /** The rein-connect computer in front, or null. */
  remote: { id: string; name: string } | null;
  /** The directly paired computer (stored, waiting or pinned), or null. */
  direct: { id: string; endpoint: string; label: string | null } | null;
};

/** A tab whose own plaintext daemon is the one in front. */
export const PLAINTEXT_WAY_IN: WayIn = { remote: null, direct: null };

/** What a browser tab uses now: the saved daemon (or the default) and token. */
export type BrowserDaemon = {
  daemon: string;
  token: string | null;
  saved: boolean;
  /** The token saved for the default daemon (`rein.token`). */
  defaultToken?: string | null;
  /** What boot dials in front of the daemon; absent means nothing. */
  wayIn?: WayIn;
};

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
  /** The plaintext daemon this browser uses now, as `host:port`. */
  current: string;
  /**
   * What a yes takes the place of besides that daemon: the rein-connect
   * computer in front and the direct pairing, as the card names them.
   */
  replaces: WayIn;
  /**
   * A link to the default daemon with no token: a yes goes back to it with
   * the token saved for it here.
   */
  usesSavedToken: boolean;
  /**
   * The daemon is this tab's own and the link brings a different token, so
   * a yes replaces the saved one.
   */
  replacesSavedToken: boolean;
  /** Redrawn because what it replaces changed since it was first shown. */
  changed?: boolean;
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
    // `ws://h/ws#` has an empty `hash` but still a fragment, which a
    // WebSocket URL may not carry: every dial would throw.
    if (url.username || url.password || url.hash || value.includes("#") || !url.hostname) {
      return null;
    }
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
 * The daemon and token a browser tab uses: the record saved on a yes, with
 * its own token, else the default loopback daemon with the token saved for
 * it (what every earlier build used). Never anything from the address bar.
 */
export function browserDaemon(wayIn: WayIn = PLAINTEXT_WAY_IN): BrowserDaemon {
  const record = savedRecord();
  const defaultToken = peekSecret(TOKEN_KEY);
  if (record) {
    return { daemon: record.daemon, token: record.token, saved: true, defaultToken, wayIn };
  }
  return { daemon: DEFAULT_WS_URL, token: defaultToken, saved: false, defaultToken, wayIn };
}

/**
 * What boot dials in front of this tab's plaintext daemon, in boot's order:
 * the rein-connect computer in use, and a direct pairing (stored, waiting
 * for its first handshake, or pinned).
 */
export async function browserWayIn(): Promise<WayIn> {
  const active = readActiveRemote();
  const remote = active ? { id: active.machineId, name: active.machineName } : null;
  if (peekSecret(PAIRING_URI_KEY) === null && !hasStoredSecurity()) return { remote, direct: null };
  const computer = await directComputerInUse();
  return {
    remote,
    // A stored pairing nothing can name still selects Noise at boot.
    direct: computer
      ? { id: computer.daemonPublic, endpoint: computer.endpoint, label: computer.label }
      : { id: "", endpoint: "", label: null },
  };
}

/** Whether two measures of {@link WayIn} name the same computers. */
export function sameWayIn(a: WayIn, b: WayIn): boolean {
  return (
    (a.remote?.id ?? null) === (b.remote?.id ?? null) &&
    (a.direct === null) === (b.direct === null) &&
    (a.direct?.id ?? null) === (b.direct?.id ?? null)
  );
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
  const wayIn = current.wayIn ?? PLAINTEXT_WAY_IN;
  // A direct pairing is dialed instead of the plaintext daemon, so a link to
  // that daemon changes which computer this tab uses. A rein-connect
  // computer in front does not stop it being this tab's own daemon.
  const sameDaemon = daemon === current.daemon && wayIn.direct === null;
  if (sameDaemon && (token === null || token === current.token)) return { kind: "same" };
  const url = new URL(daemon);
  const toDefault = daemon === DEFAULT_WS_URL;
  return {
    kind: "daemon",
    raw: `daemon:${daemon}${token === null ? "" : "#token"}`,
    daemon,
    host: hostOf(daemon),
    token,
    tokenOnly: sameDaemon && wayIn.remote === null,
    current: hostOf(current.daemon),
    replaces: wayIn,
    usesSavedToken: toDefault && token === null && Boolean(current.defaultToken),
    replacesSavedToken: daemon === current.daemon && token !== null && token !== current.token,
    plaintextRemote: url.protocol === "ws:" && !isLoopbackHost(url),
  };
}

/**
 * Starts the page again on the inbox, keeping its other parameters: every
 * connection then starts on the daemon just saved. `?secure=`, `?relay=` and
 * `?connect=` are dropped: they rode in on the same link, and must not choose
 * the transport for the daemon the person said yes to.
 */
function restartOnInbox(): void {
  window.location.replace(inboxRestartAddress(window.location.search));
}

/** The inbox address {@link restartOnInbox} goes to from a page with `search`. */
export function inboxRestartAddress(search: string): string {
  const params = new URLSearchParams(search);
  for (const key of ["secure", "relay", "connect"]) params.delete(key);
  const kept = params.toString();
  return `${withBase("/")}${kept ? `?${kept}` : ""}`;
}

/**
 * Saves `daemon` and its token as a browser tab's own. The default daemon
 * keeps its token in `rein.token` (a null token keeps the one saved); any
 * other daemon's goes in its own `rein.pairing` record, so the default's is
 * never lost. On a failure both keys are put back as they were and the error
 * is thrown on.
 */
export async function saveBrowserDaemon(daemon: string, token: string | null): Promise<void> {
  const before = { token: peekSecret(TOKEN_KEY), record: peekSecret(DAEMON_PAIRING_KEY) };
  try {
    if (daemon === DEFAULT_WS_URL) {
      if (token !== null) await setSecret(TOKEN_KEY, token);
      await deleteSecret(DAEMON_PAIRING_KEY);
    } else {
      await setSecret(DAEMON_PAIRING_KEY, JSON.stringify({ daemon, token }));
    }
  } catch (error) {
    await restore(TOKEN_KEY, before.token);
    await restore(DAEMON_PAIRING_KEY, before.record);
    throw error;
  }
}

async function restore(key: string, value: string | null): Promise<void> {
  try {
    if (value === null) await deleteSecret(key);
    else await setSecret(key, value);
  } catch {
    // The store refused the write too; nothing more can be put back.
  }
}

/**
 * The person said yes to a daemon offer: saves the daemon and its token as
 * this browser's own, then starts the page again on it. The address bar
 * already holds neither value.
 *
 * Like `adoptDaemon` on Add a computer, everything boot would dial first
 * gives way, as the card said: a direct pairing is forgotten and the
 * rein-connect computer in front steps back (it stays on the account). The
 * restart then comes up on this daemon, so the yes takes effect now and
 * nothing switches later when one of them goes.
 *
 * The daemon is saved first: a store that refuses it leaves the pairing and
 * the computer in front as they were.
 */
export async function acceptDaemonLink(
  offer: DaemonLinkOffer,
  reload: () => void = restartOnInbox,
): Promise<void> {
  // What is stored of the pairing that gives way could not go with it (ADR-321).
  if (isLeftOver()) throw new Error(i18n.t("shell:leftOver.description"));
  await saveBrowserDaemon(offer.daemon, offer.token);
  await forgetDirectPairing();
  clearActiveRemote();
  reload();
}
