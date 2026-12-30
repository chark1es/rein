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
 * - read a pairing from a cold-start deep link, a warm deep link, or the
 *   Android Keystore, acting on each launch link once however often the page
 *   reloads or the process restarts (`deliveredLinks.ts`); a warm link is
 *   always acted on. A direct `rein://pair?e=&d=&p=` or rein-connect
 *   `rein://pair?c=&m=` link is only offered on Add a computer, where the
 *   person must say yes before anything changes (`linkOffer.ts`, ADR-230); a
 *   `rein://connect?daemon=&token=` link works in debug builds only;
 * - persist it through the platform secret store (Android Keystore / iOS
 *   Keychain behind `secret_*`), never `localStorage` (ADR-016, ADR-038);
 * - put only the non-secret `?daemon=` on the URL; the token stays in the
 *   secret store and an in-memory cache that `lib/client/config.ts` reads;
 * - open the thread a tapped alert names, cold or warm;
 * - offer a `rein://new-thread?prompt=…` link for review (`features/promptLinks`);
 * - make `env(safe-area-inset-*)` available by forcing `viewport-fit=cover`.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { offerPromptLink } from "@/features/promptLinks/offers";
import { isPromptLink } from "@/features/promptLinks/promptLink";
import { clearActiveRemote, readActiveRemote } from "@/features/remote/active";
import { clearBlockCache } from "@/lib/blockCache";
import {
  type DirectPairing,
  decodeDirectPairing,
  directComputerInUse,
  forgetDirectPairing,
  hasStoredSecurity,
} from "@/lib/client/secure";
import { loadTransportWasm } from "@/lib/client/wasm";
import { clearHighlightCache } from "@/lib/highlightCache";
import { i18n } from "@/lib/i18n";
import { isAppProtocol } from "@/lib/legacy";
import {
  openLinkedThread,
  pushToast,
  releaseKeptLogs,
  setAppAway,
  type ThreadLinkTarget,
  trimKeptLogs,
} from "@/lib/store/appStore";
import { SCOPE_SEPARATOR } from "@/lib/store/machines";
import { watchAppAway } from "./appAway";
import {
  browserDaemon,
  browserWayIn,
  readBrowserDaemonLink,
  saveBrowserDaemon,
} from "./daemonLink";
import { markDelivered, takeUndelivered } from "./deliveredLinks";
import { hostedPageCannotOpen, isHostedWeb } from "./hosted";
import { directLinkOffer, offerPairingLink, recordAnsweredLaunchLinks } from "./linkOffer";
import { watchMemoryPressure } from "./memoryPressure";
import { noteLinkArrived } from "./otaSafeApply";
import {
  parsePairingUrl as classifyPairingUrl,
  connectPairingExpired,
  isDirectPairingUrl,
  LinkError,
  linkErrorText,
  parseConnectPairing,
} from "./pairingUrl";
import { rememberOidcCallback } from "./pending";
import { DEV_CONNECT } from "./phoneStart";
import { nativeTakePendingPushLink } from "./push";
import {
  addressBarIsTrusted,
  getSecret,
  peekSecret,
  prepareSecrets,
  setSecret,
  takeBootDaemonLink,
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
 * Parses the notification deep link: `rein://thread/<machine>/<thread>` from
 * a newer Connect, which names the computer the thread is on (ADR-221), or
 * the bare `rein://thread/<thread>` an older one sends. Each part is one
 * percent-encoded path segment.
 *
 * The bare form also carries a scoped id from a glance widget row
 * (`<thread>@@machine:<key>`), as it did before; the two-part form never does.
 * A tapped alert opens exactly one thread; returns null for every other link.
 */
export function parseThreadUrl(raw: string): ThreadLinkTarget | null {
  try {
    const url = new URL(raw);
    if (!isAppProtocol(url.protocol)) return null;
    if (url.hostname !== "thread") return null;
    const parts = url.pathname
      .split("/")
      .filter((part) => part.length > 0)
      .map((part) => decodeURIComponent(part));
    if (parts.some((part) => part.length === 0)) return null;
    if (parts.length === 1) return { threadId: parts[0] as string, machineId: null };
    if (parts.length === 2) {
      // Each part names one plain id: a scoped thread id (`t@@machine:B`)
      // would otherwise bring a third computer to the front.
      if (parts.some((part) => part.includes(SCOPE_SEPARATOR))) return null;
      return { threadId: parts[1] as string, machineId: parts[0] as string };
    }
    return null;
  } catch {
    return null;
  }
}

/** Opens a thread once the shell has rendered, for a cold-start tap. */
function openThreadLink(target: ThreadLinkTarget): void {
  window.setTimeout(() => openLinkedThread(target), 0);
}

/**
 * What a pairing link asks of this adapter: commit a daemon URL and token (a
 * debug build's emulator launch), or offer a direct or rein-connect pairing
 * to the person. Sign-in callbacks are handed to the remote store here, and
 * come back as null.
 */
type LinkAction =
  | { kind: "daemon"; pairing: Pairing }
  | { kind: "direct"; raw: string }
  | { kind: "connect"; raw: string };

/**
 * Parses `rein://connect|pair?...`, returning null for links the app consumes.
 * Throws a worded error for a link that cannot be used.
 */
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

  // A connect pairing QR names the relay, machine and daemon Noise key, and a
  // direct QR a one-time PSK and a LAN/tailnet endpoint. Either is offered on
  // Add a computer (`offerLink`); nothing is claimed or stored before a yes.
  if (parsed.kind === "connect" || parsed.kind === "direct") {
    return { kind: parsed.kind, raw: parsed.raw };
  }

  // A daemon URL and bearer token is the emulator script's launch, and only
  // debug builds take it, as only they offer the URL form. In a release build
  // any page or app could open one and point the phone at its own daemon.
  if (!DEV_CONNECT) {
    throw new LinkError(() => i18n.t("shell:pairingLinkErrors.daemonLinkDevOnly"));
  }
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
 * way to it. With `beforeMount` (boot, before anything read the address) the
 * URL changes in place, with no reload.
 *
 * The daemon URL is a non-secret address and stays in the query string so a
 * reload boots against the right host. The token is written to the platform
 * secret store and never to `localStorage` or the URL.
 */
export async function commitPairing(
  pairing: Pairing,
  { reload = false, beforeMount = false }: { reload?: boolean; beforeMount?: boolean } = {},
): Promise<void> {
  const url = new URL(window.location.href);
  const daemonChanged = url.searchParams.get("daemon") !== pairing.daemon;

  let tokenChanged: boolean;
  if (addressBarIsTrusted()) {
    tokenChanged = peekSecret(TOKEN_KEY) !== pairing.token;
    await setSecret(TOKEN_KEY, pairing.token);
    await setSecret(PAIRING_KEY, JSON.stringify(pairing));
  } else {
    // A browser tab (ADR-230): `rein.token` belongs to the default daemon
    // only, so another daemon's token goes in its own record.
    tokenChanged = browserDaemon().token !== pairing.token;
    await saveBrowserDaemon(pairing.daemon, pairing.token);
  }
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
  // Before React mounts nothing has read the address yet: the URL is put
  // right in place. A reload would lose this page's memory, such as a
  // launch link offered on Add a computer that is already marked delivered.
  if (beforeMount) {
    window.history.replaceState(window.history.state, "", url.toString());
    return;
  }
  window.location.replace(url.toString());
}

/**
 * Whether acting on a link changes stored state, so a new process must not
 * replay it either. Opening a thread changes nothing: the next alert for the
 * same thread, tapped after the app was closed, has to open it again. Nor
 * does a prompt link: it only shows a review, and a shared link may be opened
 * again another day.
 */
function isDurableLink(raw: string): boolean {
  return parseThreadUrl(raw) === null && !isPromptLink(raw);
}

/**
 * Whether a link is a direct or rein-connect pairing, which only makes an
 * offer (ADR-230). It is recorded as delivered when the person answers the
 * offer (`linkOffer.ts`), or when it turns out unusable, not when it is read:
 * an app killed before the answer offers it again on its next start.
 */
function isOfferLink(raw: string): boolean {
  try {
    const kind = classifyPairingUrl(raw)?.kind;
    return kind === "direct" || kind === "connect";
  } catch {
    return false;
  }
}

/**
 * Stores the daemon a `rein://connect?daemon=&token=` link names. Only a debug
 * build gets here (the emulator script's launch, `DEV_CONNECT`;
 * `readPairingLink` refuses the link in a release build, ADR-230). It is the
 * computer in use from now on, like the debug URL form: every other computer
 * gives way, a stored direct pairing (which boot would otherwise still prefer,
 * a pinned daemon selecting the encrypted transport) and a rein-connect
 * machine.
 */
async function adoptDaemonLink(pairing: Pairing): Promise<void> {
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
      isOfferLink,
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
  // Its shape first, so the gate never rests on the decoder alone: an app
  // link to `pair` with an endpoint, a daemon key and a secret. A web page
  // that carries the same fields is not a pairing link.
  if (!isDirectPairingUrl(raw)) throw directLinkError();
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
 * Offers a direct or rein-connect pairing link on Add a computer (ADR-230).
 *
 * A direct link goes through {@link readDirectLink} first, so a broken one is
 * refused with its reason and never offered. Nothing is stored, claimed or
 * replaced here: the offer names the computer and its address, and only the
 * person's yes on Add a computer acts on it, through the same hand-off as a
 * scanned QR. Throws a worded error for a link that cannot be used.
 */
async function offerLink(action: { kind: "direct" | "connect"; raw: string }): Promise<void> {
  if (action.kind === "connect") {
    // The claim's own decoder and expiry check: a link `pairMachine` would
    // refuse after the tap is refused now, with no offer.
    const payload = parseConnectPairing(action.raw);
    if (!payload) throw new LinkError(() => i18n.t("shell:pairingLinkErrors.notPairingLink"));
    if (connectPairingExpired(payload)) {
      throw new LinkError(() => i18n.t("shell:pairingErrors.expired"));
    }
    offerPairingLink({
      kind: "connect",
      raw: action.raw,
      relay: payload.connectUrl,
      machineId: payload.machineId,
    });
    return;
  }
  const link = await readDirectLink(action.raw);
  offerPairingLink(
    directLinkOffer({ raw: link.raw, ...link.pairing }, await directComputerInUse()),
  );
}

/**
 * Offers the `?pair=` a browser page was opened with: the page `reind` serves
 * and the hosted web app (ADR-098) alike. Any web page, chat or email can
 * link to either with a pairing for its own computer, so it is a link from
 * outside like any other (ADR-230): it goes through {@link readDirectLink}
 * and is only offered on Add a computer. Nothing is stored and the computer
 * in use stays selected until the person's yes. A link that fails the decoder
 * or the endpoint check (or is not a direct pairing at all) makes no offer,
 * and the shell says why once ({@link reportLaunchLinkFailures}). The link
 * is already off the address bar.
 */
async function offerBootPairing(): Promise<void> {
  const raw = takeBootPairing();
  if (raw === null) return;
  // Demo mode (ADR-069) keeps no pairing, and leaving it is the way to pair.
  if (isDemoMode()) return;
  try {
    const link = await readDirectLink(raw);
    offerPairingLink(
      directLinkOffer({ raw: link.raw, ...link.pairing }, await directComputerInUse()),
    );
  } catch (error) {
    launchFailures.push(error);
  }
}

/**
 * Offers the `?daemon=` / `?token=` a browser tab was opened with (ADR-230).
 * Any web page, chat or email can link to the tab with its own daemon, so
 * the address bar never chooses it: a link that changes nothing is simply
 * gone from the address bar, any other is offered on Add a computer and
 * stored only on the person's yes. A link that names a value twice or a
 * daemon that cannot be dialed makes no offer, and the shell says why once.
 * The desktop and phone shells and the hosted web app never get here
 * (`takeBootDaemonLink` is null there).
 */
async function offerBootDaemonLink(): Promise<void> {
  const link = takeBootDaemonLink();
  if (link === null) return;
  // Demo mode (ADR-069) dials no daemon at all.
  if (isDemoMode()) return;
  try {
    // Measured against what boot really dials: a direct pairing or a
    // rein-connect computer in front is named on the card, and gives way on
    // a yes.
    const decision = readBrowserDaemonLink(link, browserDaemon(await browserWayIn()));
    if (decision.kind === "daemon") offerPairingLink(decision);
  } catch (error) {
    launchFailures.push(error);
  }
}

/**
 * The debug daemon pairing among the launch links, or null once a direct or
 * rein-connect link was offered. A broken one is reported, not hidden.
 *
 * Only one link is offered. Every other pairing link in the launch set is
 * recorded as handled before this returns: `takeUndelivered` left them for an
 * answer that never comes, so they would otherwise surface on a later start
 * as stale offers once the person answered this one.
 */
async function coldStartPairing(links: readonly string[]): Promise<Pairing | null> {
  let offered: string | null = null;
  try {
    for (const raw of links) {
      try {
        const action = readPairingLink(raw);
        if (action?.kind === "daemon") return action.pairing;
        if (action) {
          await offerLink(action);
          offered = raw;
          return null;
        }
      } catch (error) {
        // Keep looking: one malformed URL should not hide a good one. An
        // unusable pairing link has nothing to offer again: said once is enough.
        launchFailures.push(error);
      }
    }
    return null;
  } finally {
    markDelivered(
      links.filter((raw) => raw !== offered && isOfferLink(raw)),
      isDurableLink,
    );
  }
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
  // Shown for review once the shell has rendered; nothing is filled in here.
  for (const raw of links) offerPromptLink(raw);

  // Demo mode (ADR-069) runs on sample data: no pairing is read or stored, so
  // nothing from it can reach the real session.
  if (isDemoMode()) return;

  // 1. A debug build's daemon link wins over stored state: the emulator
  //    script launched it. A direct or rein-connect link was only offered.
  const linked = (await coldStartPairing(links)) ?? currentQueryPairing();
  if (linked) {
    await adoptDaemonLink(linked);
    return;
  }

  // 2. A direct pairing stored earlier has no daemon token: the client
  //    bootstrap consumes its URI.
  if (peekSecret(DIRECT_PAIRING_KEY)) return;

  // 3. Nothing in the URL: reuse the Keystore pairing, in place.
  const stored = await readStoredPairing();
  if (stored) await commitPairing(stored, { beforeMount: true });

  // Otherwise the app opens on home. A rein-connect machine reconnects there
  // on its own; with nothing at all, home says "No computer connected" and
  // offers Add a computer (ADR-083). No screen is drawn in front of React.
}

/**
 * Boots the platform layer before React mounts.
 *
 * Every shell loads its secret store first: `readBootConfig()` is synchronous
 * and needs the daemon token from the cache. Every page then offers the
 * `?pair=` it was opened with, if any (ADR-230). On a mobile shell this also
 * consumes a cold-start pairing/deep link and repaints the safe-area CSS.
 */
export async function preparePlatform(): Promise<void> {
  // The first encrypted dial needs the transport module: it loads beside the
  // secrets and the first render, not after them. One that fails to load
  // here is fetched again by the dial.
  const warmTransport = () => void loadTransportWasm().catch(() => undefined);
  const remote = !isDemoMode() && readActiveRemote() !== null;
  if (remote) warmTransport();
  await prepareSecrets();
  if (!remote && !isDemoMode() && hasStoredSecurity()) warmTransport();
  if (isMobileShell) recordAnsweredLaunchLinks();
  await offerBootPairing();
  await offerBootDaemonLink();
  if (!isMobileShell) return;
  watchDeepLinks();
  // Android keeps the page running once the app is put away; iOS suspends it.
  if (/Android/i.test(window.navigator.userAgent)) {
    watchAppAway({ document, window, setAway: setAppAway });
  }
  // Short of memory: drop what can be read again before the system kills
  // the WebView's renderer for it. A trip to the background (Android 14+)
  // only drops what was read ahead.
  watchMemoryPressure({
    window,
    release: () => {
      releaseKeptLogs();
      clearHighlightCache();
      clearBlockCache();
    },
    trim: trimKeptLogs,
  });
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
    // A link or notification tap came with this return: switching to a
    // staged interface now would reload over what it opens (a pairing offer).
    noteLinkArrived();
    // A warm link is a delivery the person just made, so it is always acted
    // on, even one seen before. The plugin now answers `getCurrent` with it
    // too; recorded here, the next start does not act on it again. A pairing
    // link is recorded once its offer is answered instead, so an app killed
    // before the answer offers it again (ADR-230).
    markDelivered(
      detail.filter((raw): raw is string => typeof raw === "string" && !isOfferLink(raw)),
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
        if (offerPromptLink(raw)) return;
        // The demo stores no pairing; leaving it is the way to pair for real.
        if (isDemoMode()) continue;
        // Sign-in callbacks are handed to the remote store inside
        // `readPairingLink`. A direct or rein-connect pairing is offered on
        // Add a computer and changes nothing until the person says yes
        // (ADR-230); a debug build's daemon URL and token are committed here.
        const action = readPairingLink(raw);
        if (action?.kind === "daemon") {
          void adoptDaemonLink(action.pairing).catch(linkFailed);
          return;
        }
        if (action) {
          void offerLink(action).catch((error: unknown) => {
            markDelivered([raw], isDurableLink);
            linkFailed(error);
          });
          return;
        }
      } catch (error) {
        linkFailed(error);
        return;
      }
    }
  });
}
