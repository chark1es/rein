/**
 * Mobile platform adapter.
 *
 * The shared React bundle's link to the Tauri mobile shell, run before React
 * mounts. It draws nothing: the phone opens on its thread list, and a phone
 * with no computer shows "No computer connected" there, with the Add a
 * computer screen behind it (ADR-083).
 *
 * Responsibilities, all Android/iOS-only and inert in a browser or on desktop:
 *
 * - read a pairing from a cold-start deep link (`rein://connect?daemon=&token=`,
 *   a direct `rein://pair?e=&d=&p=` or a rein-connect `rein://pair?c=&m=`), a
 *   warm deep link, or the Android Keystore, acting on each launch link once
 *   however often the page reloads or the process restarts
 *   (`deliveredLinks.ts`); a warm link is always acted on;
 * - persist it through the platform secret store (Android Keystore / iOS
 *   Keychain behind `secret_*`), never `localStorage` (ADR-016, ADR-038);
 * - put only the non-secret `?daemon=` on the URL; the token stays in the
 *   secret store and an in-memory cache that `lib/client/config.ts` reads;
 * - open the thread a tapped alert names, cold or warm;
 * - make `env(safe-area-inset-*)` available by forcing `viewport-fit=cover`.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { clearActiveRemote, readActiveRemote } from "@/features/remote/active";
import {
  type DirectPairing,
  decodeDirectPairing,
  forgetDirectPairing,
  hasStoredSecurity,
} from "@/lib/client/secure";
import { i18n } from "@/lib/i18n";
import { isAppProtocol } from "@/lib/legacy";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate, openThread, pushToast } from "@/lib/store/appStore";
import { markDelivered, takeUndelivered } from "./deliveredLinks";
import { hostedPageCannotOpen, isHostedWeb } from "./hosted";
import { parsePairingUrl as classifyPairingUrl, LinkError, linkErrorText } from "./pairingUrl";
import { rememberConnectPair, rememberOidcCallback } from "./pending";
import { DEV_CONNECT } from "./phoneStart";
import { nativeTakePendingPushLink } from "./push";
import {
  getSecret,
  peekSecret,
  prepareSecrets,
  rememberSecret,
  setSecret,
  takeBootPairing,
} from "./secrets";

const PAIRING_KEY = "rein.pairing";
const TOKEN_KEY = "rein.token";
const DIRECT_PAIRING_KEY = "rein.secure.pairing-uri";

type TauriInternals = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
};

type Pairing = { daemon: string; token: string };

function tauri(): TauriInternals | null {
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  return typeof candidate?.invoke === "function" ? candidate : null;
}

const internals = tauri();
const isMobileShell =
  internals !== null && /Android|iPhone|iPad|iPod/i.test(window.navigator.userAgent);

/** Normalises what someone types or scans into a WebSocket URL. */
export function normaliseDaemon(raw: string): string {
  let value = raw.trim();
  if (value.length === 0) throw new LinkError(() => i18n.t("shell:pairingLinkErrors.enterUrl"));

  // `10.0.2.2:47800` and `http://host:47800` are the two things people paste
  // most often; the protocol must become ws/wss, and `/ws` is the daemon route.
  if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(value)) value = `ws://${value}`;
  const url = new URL(value);
  if (url.protocol === "http:") url.protocol = "ws:";
  if (url.protocol === "https:") url.protocol = "wss:";
  if (url.protocol !== "ws:" && url.protocol !== "wss:") {
    throw new LinkError(() => i18n.t("shell:pairingLinkErrors.badScheme"));
  }
  if (url.pathname === "" || url.pathname === "/") url.pathname = "/ws";
  return url.toString();
}

/**
 * Parses the notification deep link `rein://thread/<id>`.
 *
 * A tapped alert opens exactly one thread; returns null for every other link.
 */
export function parseThreadUrl(raw: string): string | null {
  try {
    const url = new URL(raw);
    if (!isAppProtocol(url.protocol)) return null;
    if (url.hostname !== "thread") return null;
    const id = decodeURIComponent(url.pathname.replace(/^\/+/, "").replace(/\/+$/, ""));
    return id.length > 0 ? id : null;
  } catch {
    return null;
  }
}

/** Opens a thread once the shell has rendered, for a cold-start tap. */
function openThreadLink(threadId: string): void {
  window.setTimeout(() => openThread(threadId), 0);
}

/**
 * What a pairing link asks of this adapter: commit a daemon URL and token, or
 * take on a direct pairing. Sign-in callbacks and rein-connect pairings are
 * handed to the remote store here, and come back as null.
 */
type LinkAction = { kind: "daemon"; pairing: Pairing } | { kind: "direct"; raw: string };

/** Parses `rein://connect|pair?...`, returning null for links the app consumes. */
function readPairingLink(raw: string): LinkAction | null {
  const parsed = classifyPairingUrl(raw);
  if (!parsed) return null;

  if (parsed.kind === "oidc") {
    // A cold-start link arrives before React mounts, so keep it in memory for
    // the remote store; an authorization code is never written to storage.
    rememberOidcCallback(parsed.detail);
    window.dispatchEvent(new CustomEvent("rein-oidc-callback", { detail: parsed.detail }));
    return null;
  }

  // A connect pairing QR names the relay, machine and daemon Noise key; the
  // remote feature claims it. It carries no daemon token. The Add a computer
  // screen is where its outcome shows: a sign-in it needs, or an error; a
  // claim that works moves on to the code check.
  if (parsed.kind === "connect") {
    rememberConnectPair(parsed.raw);
    navigate(ADD_COMPUTER_ROUTE);
    window.dispatchEvent(new CustomEvent("rein-connect-pair", { detail: parsed.raw }));
    return null;
  }

  // A direct QR carries a one-time PSK and a LAN/tailnet endpoint instead of
  // a token; it is decoded before anything is stored.
  if (parsed.kind === "direct") return { kind: "direct", raw: parsed.raw };

  return {
    kind: "daemon",
    pairing: { daemon: normaliseDaemon(parsed.daemon), token: parsed.token },
  };
}

function currentQueryPairing(): Pairing | null {
  const params = new URLSearchParams(window.location.search);
  const daemon = params.get("daemon");
  const token = params.get("token");
  if (!daemon || !token) return null;
  return { daemon: normaliseDaemon(daemon), token };
}

async function readStoredPairing(): Promise<Pairing | null> {
  try {
    const raw = (await getSecret(PAIRING_KEY)) ?? (await getSecret(TOKEN_KEY)) ?? null;
    if (!raw) return null;
    // Older builds stored only the token in `rein.token`; the pairing record
    // is JSON. Accept either so an upgrade keeps the device connected.
    if (!raw.trimStart().startsWith("{")) {
      const daemon = new URLSearchParams(window.location.search).get("daemon");
      return daemon ? { daemon: normaliseDaemon(daemon), token: raw } : null;
    }
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) return null;
    const record = parsed as Record<string, unknown>;
    if (typeof record.daemon !== "string" || typeof record.token !== "string") return null;
    return { daemon: normaliseDaemon(record.daemon), token: record.token };
  } catch {
    return null;
  }
}

/**
 * Persists a pairing everywhere the app needs it, reloading only when the URL
 * or the token actually changed, or when `reload` says another computer gave
 * way to it.
 *
 * The daemon URL is a non-secret address and stays in the query string so a
 * reload boots against the right host. The token is written to the platform
 * secret store and never to `localStorage` or the URL.
 */
export async function commitPairing(
  pairing: Pairing,
  { reload = false }: { reload?: boolean } = {},
): Promise<void> {
  const tokenChanged = peekSecret(TOKEN_KEY) !== pairing.token;
  const url = new URL(window.location.href);
  const daemonChanged = url.searchParams.get("daemon") !== pairing.daemon;

  await setSecret(TOKEN_KEY, pairing.token);
  await setSecret(PAIRING_KEY, JSON.stringify(pairing));
  // Clean up anything a pre-ADR-038 build left behind, including the token
  // from a dev deep link that put it in the address bar.
  try {
    window.localStorage.removeItem(TOKEN_KEY);
    window.localStorage.removeItem("rein.daemon");
    window.localStorage.removeItem(PAIRING_KEY);
  } catch {
    // A locked-down webview has nothing to clean.
  }

  if (!tokenChanged && !daemonChanged && !reload) return;

  url.searchParams.set("daemon", pairing.daemon);
  url.searchParams.delete("token");
  window.location.replace(url.toString());
}

/**
 * Whether acting on a link changes stored state, so a new process must not
 * replay it either. Opening a thread changes nothing: the next alert for the
 * same thread, tapped after the app was closed, has to open it again.
 */
function isDurableLink(raw: string): boolean {
  return parseThreadUrl(raw) === null;
}

/**
 * Stores the daemon a `rein://connect?daemon=&token=` link names.
 *
 * In a debug build (the emulator script's launch, `DEV_CONNECT`) it is the
 * computer in use from now on, like the debug URL form: every other computer
 * gives way, a stored direct pairing (which boot would otherwise still prefer,
 * a pinned daemon selecting the encrypted transport) and a rein-connect
 * machine. A release build keeps ADR-083's rule: a computer in use keeps
 * precedence, so a link another app opens cannot quietly move a connected
 * phone; the daemon is stored and takes over once that computer is gone.
 */
async function adoptDaemonLink(pairing: Pairing): Promise<void> {
  if (!DEV_CONNECT) {
    await commitPairing(pairing);
    return;
  }
  const gaveWay =
    readActiveRemote() !== null || hasStoredSecurity() || peekSecret(DIRECT_PAIRING_KEY) !== null;
  await forgetDirectPairing();
  clearActiveRemote();
  await commitPairing(pairing, { reload: gaveWay });
}

/**
 * The `rein://` links that opened this activity and were not acted on yet,
 * read once per page load. The plugin keeps answering with the launching link
 * for the activity's whole life, and Android hands a process restored from
 * Recents the same intent, so a reload or a restart would otherwise act on it
 * again: see `deliveredLinks.ts`.
 */
async function launchLinks(): Promise<string[]> {
  if (!internals) return [];
  try {
    const urls = await internals.invoke<unknown>("deep_link_current");
    if (!Array.isArray(urls)) return [];
    return takeUndelivered(
      urls.filter((url): url is string => typeof url === "string"),
      isDurableLink,
    );
  } catch {
    // Older shells may not expose the command; taps and Add a computer still work.
    return [];
  }
}

function coldStartThread(links: readonly string[]): void {
  for (const raw of links) {
    const thread = parseThreadUrl(raw);
    if (thread) {
      openThreadLink(thread);
      return;
    }
  }
}

/**
 * Opens the thread from a notification tap that cold-started the app.
 *
 * iOS holds the tap natively because there was no page to receive its event;
 * this reads it once, after {@link watchDeepLinks} has installed the listener,
 * and takes the same route a warm tap does. A tap that arrives later is
 * dispatched as `rein-deep-link` instead, so nothing opens twice.
 */
export async function openPendingPushTap(): Promise<void> {
  const link = await nativeTakePendingPushLink();
  if (!link) return;
  const thread = parseThreadUrl(link);
  if (thread) openThreadLink(thread);
}

/**
 * Failures from links read before React mounted. A toast raised then would
 * be lost (the toaster is not listening yet), so they wait for
 * {@link reportLaunchLinkFailures}, which words them: the locale may not
 * have loaded when they happened.
 */
const launchFailures: unknown[] = [];

/** Says why a cold-start link could not be used, once the app can show it. */
export function reportLaunchLinkFailures(): void {
  for (const failure of launchFailures.splice(0)) linkFailed(failure);
}

declare const directLinkChecked: unique symbol;

/**
 * A direct pairing link that {@link readDirectLink} accepted. Only that
 * function makes one, and storing a direct pairing takes one, so no path
 * (cold or warm link, scan, paste) changes stored state with a link it did
 * not fully check.
 */
export type DirectLink = {
  readonly raw: string;
  readonly pairing: DirectPairing;
  readonly [directLinkChecked]: true;
};

/**
 * The one gate for a direct `rein://pair?e=&d=&p=` link. It decodes the keys
 * with the transport's own decoder and the endpoint exactly as the transport
 * will dial it, and returns the checked link, or throws the worded
 * {@link directLinkError}. Nothing is stored or replaced before it returns.
 */
export async function readDirectLink(raw: string): Promise<DirectLink> {
  let pairing: DirectPairing;
  try {
    pairing = await decodeDirectPairing(raw);
  } catch {
    throw directLinkError();
  }
  // The relay serves the hosted app with `connect-src 'self' wss:` (ADR-098),
  // so a plain `ws://` socket is blocked whatever the page's own scheme,
  // loopback included, and a direct pairing has no relay to fall back on.
  if (hostedPageCannotOpen(pairing.url)) {
    throw new LinkError(() => i18n.t("shell:pairingLinkErrors.directLinkInsecure"));
  }
  return { raw, pairing } as DirectLink;
}

/**
 * Takes on a direct LAN/Tailscale pairing from a link that opened the app.
 *
 * It goes through {@link readDirectLink} first, so a broken link replaces
 * nothing. Then it is the computer the person chose: a rein-connect machine
 * in use gives way, and the client bootstrap reads the stored URI and
 * selects Noise, exactly as `?pair=` does in a browser.
 */
async function coldStartDirect(raw: string): Promise<boolean> {
  let link: DirectLink;
  try {
    link = await readDirectLink(raw);
  } catch (error) {
    launchFailures.push(error);
    return false;
  }
  clearActiveRemote();
  rememberSecret(DIRECT_PAIRING_KEY, link.raw);
  return true;
}

/**
 * Takes on the `?pair=` the hosted web app was opened with (ADR-098), through
 * {@link readDirectLink} like every other direct link: one that fails the
 * decoder or the endpoint check is not stored, the computer in use stays
 * selected, and the shell says why once ({@link reportLaunchLinkFailures}).
 * The link is already off the address bar. One that passes is stored for the
 * client bootstrap, as `?pair=` always was; a rein-connect machine in use
 * keeps precedence over it, as before.
 */
async function adoptBootPairing(): Promise<void> {
  const raw = takeBootPairing();
  if (raw === null) return;
  let link: DirectLink;
  try {
    link = await readDirectLink(raw);
  } catch (error) {
    launchFailures.push(error);
    return;
  }
  await setSecret(DIRECT_PAIRING_KEY, link.raw);
}

/** The first pairing among the launch links; a broken one is reported, not hidden. */
async function coldStartPairing(links: readonly string[]): Promise<Pairing | null> {
  for (const raw of links) {
    let action: LinkAction | null;
    try {
      action = readPairingLink(raw);
    } catch (error) {
      // Keep looking: one malformed URL should not hide a good one.
      launchFailures.push(error);
      continue;
    }
    if (action?.kind === "daemon") return action.pairing;
    if (action?.kind === "direct" && (await coldStartDirect(action.raw))) return null;
  }
  return null;
}

/** A direct link the transport's decoder refused, in words. */
export function directLinkError(): Error {
  // The hosted app never sends anyone to `reind pair --direct` (ADR-098).
  const key = isHostedWeb() ? "badDirectLinkHosted" : "badDirectLink";
  return new LinkError(() => i18n.t(`shell:pairingLinkErrors.${key}`));
}

function safeAreaStyle(): void {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="viewport"]');
  const content = meta?.getAttribute("content") ?? "width=device-width, initial-scale=1.0";
  if (meta && !/viewport-fit\s*=\s*cover/.test(content)) {
    meta.setAttribute("content", `${content.trim()}, viewport-fit=cover`);
  }

  const style = document.createElement("style");
  style.dataset.rein = "mobile-safe-area";
  // The page behind the app follows the system light/dark preference, as the
  // Android status bar icons do (MainActivity enables edge-to-edge with the
  // platform default styles), until a theme is on the document. Then it
  // takes the app's theme: theme-boot.js sets it before the first paint, so
  // a light app over a dark system (or the reverse) never shows the other
  // colour around the app or behind an overscroll while it starts.
  // i18n-ignore-next-line: the CSS of a <style> element, not words
  style.textContent = `
    :root {
      --rein-safe-area-top: env(safe-area-inset-top, 0px);
      --rein-safe-area-right: env(safe-area-inset-right, 0px);
      --rein-safe-area-bottom: env(safe-area-inset-bottom, 0px);
      --rein-safe-area-left: env(safe-area-inset-left, 0px);
      --rein-page-bg: oklch(0.19 0.004 260);
      color-scheme: light dark;
    }
    @media (prefers-color-scheme: light) {
      :root {
        --rein-page-bg: oklch(0.995 0.0015 260);
      }
    }
    :root.dark {
      --rein-page-bg: oklch(0.19 0.004 260);
      color-scheme: dark;
    }
    :root.light {
      --rein-page-bg: oklch(0.995 0.0015 260);
      color-scheme: light;
    }
    html, body { background: var(--rein-page-bg); }
    html { -webkit-text-size-adjust: 100%; }
    /* Android 15+ draws the WebView behind the status bar. The app shell is a
       fixed-height flex column that already pads the navigation bar for the
       bottom inset; give the same treatment to the top so the clock and the
       host status are not covered by the system status bar. Desktop and the
       browser report a zero inset, so this rule is inert there. */
    #root > :first-child {
      box-sizing: border-box;
      padding-top: env(safe-area-inset-top, 0px);
    }
  `;
  document.head.append(style);
}

async function boot(): Promise<void> {
  safeAreaStyle();
  // The links that opened the app, each acted on once, across reloads and
  // restored processes (`deliveredLinks.ts`).
  const links = await launchLinks();
  // A tapped alert that cold-started the app names a thread; `watchDeepLinks`
  // ran first, so the link this reads is handled like any other tap.
  coldStartThread(links);
  await openPendingPushTap();

  // Demo mode (ADR-069) runs on sample data: no pairing is read or stored, so
  // nothing from it can reach the real session.
  if (isDemoMode()) return;

  // 1. A warm link or a cold-start intent wins over stored state: the person
  //    just chose to pair with a specific daemon.
  const linked = (await coldStartPairing(links)) ?? currentQueryPairing();
  if (linked) {
    await adoptDaemonLink(linked);
    return;
  }

  // 2. A direct QR has no daemon token: `coldStartDirect` stored the pairing
  //    URI, and the client bootstrap consumes it.
  if (peekSecret(DIRECT_PAIRING_KEY)) return;

  // 3. Nothing in the URL: reuse the Keystore pairing.
  const stored = await readStoredPairing();
  if (stored) await commitPairing(stored);

  // Otherwise the app opens on home. A rein-connect machine reconnects there
  // on its own; with nothing at all, home says "No computer connected" and
  // offers Add a computer (ADR-083). No screen is drawn in front of React.
}

/**
 * Boots the platform layer before React mounts.
 *
 * Every shell loads its secret store first: `readBootConfig()` is synchronous
 * and needs the daemon token from the cache. On a mobile shell this also
 * consumes a cold-start pairing/deep link and repaints the safe-area CSS.
 */
export async function preparePlatform(): Promise<void> {
  await prepareSecrets();
  await adoptBootPairing();
  if (!isMobileShell) return;
  watchDeepLinks();
  await boot();
}

/** A link that could not be used says why; the app behind it carries on. */
function linkFailed(error: unknown): void {
  pushToast({
    variant: "error",
    title: i18n.t("shell:pairingLinkErrors.linkFailed"),
    description: linkErrorText(error),
  });
}

function watchDeepLinks(): void {
  window.addEventListener("rein-deep-link", (event) => {
    const detail = (event as CustomEvent<unknown>).detail;
    if (!Array.isArray(detail)) return;
    // A warm link is a delivery the person just made, so it is always acted
    // on, even one seen before. The plugin now answers `getCurrent` with it
    // too; recorded here, the next start does not act on it again.
    markDelivered(
      detail.filter((raw): raw is string => typeof raw === "string"),
      isDurableLink,
    );
    for (const raw of detail) {
      if (typeof raw !== "string") continue;
      try {
        const thread = parseThreadUrl(raw);
        if (thread) {
          openThreadLink(thread);
          return;
        }
        // The demo stores no pairing; leaving it is the way to pair for real.
        if (isDemoMode()) continue;
        // Sign-in callbacks and rein-connect links are handed to the remote
        // store inside `readPairingLink`. A direct pairing goes to Add a
        // computer's hand-off, which decodes it before anything changes; a
        // daemon URL and token are committed here.
        const action = readPairingLink(raw);
        if (action?.kind === "direct") {
          window.dispatchEvent(new CustomEvent("rein-direct-pair", { detail: action.raw }));
          return;
        }
        if (action?.kind === "daemon") {
          void adoptDaemonLink(action.pairing).catch(linkFailed);
          return;
        }
      } catch (error) {
        linkFailed(error);
        return;
      }
    }
  });
}
