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
 *   warm deep link, or the Android Keystore;
 * - persist it through the platform secret store (Android Keystore / iOS
 *   Keychain behind `secret_*`), never `localStorage` (ADR-016, ADR-038);
 * - put only the non-secret `?daemon=` on the URL; the token stays in the
 *   secret store and an in-memory cache that `lib/client/config.ts` reads;
 * - open the thread a tapped alert names, cold or warm;
 * - make `env(safe-area-inset-*)` available by forcing `viewport-fit=cover`.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { i18n } from "@/lib/i18n";
import { isAppProtocol } from "@/lib/legacy";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate, openThread, pushToast } from "@/lib/store/appStore";
import { parsePairingUrl as classifyPairingUrl } from "./pairingUrl";
import { rememberConnectPair, rememberOidcCallback } from "./pending";
import { nativeTakePendingPushLink } from "./push";
import { getSecret, peekSecret, prepareSecrets, rememberSecret, setSecret } from "./secrets";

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
  if (value.length === 0) throw new Error(i18n.t("pairing:add.advanced.enterUrl"));

  // `10.0.2.2:47800` and `http://host:47800` are the two things people paste
  // most often; the protocol must become ws/wss, and `/ws` is the daemon route.
  if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(value)) value = `ws://${value}`;
  const url = new URL(value);
  if (url.protocol === "http:") url.protocol = "ws:";
  if (url.protocol === "https:") url.protocol = "wss:";
  if (url.protocol !== "ws:" && url.protocol !== "wss:") {
    throw new Error(i18n.t("pairing:add.advanced.badScheme"));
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

/** Parses `rein://connect|pair?...`, returning null for links the app consumes. */
export function parsePairingUrl(raw: string): Pairing | null {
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

  // A direct QR carries a one-time PSK and a LAN/tailnet endpoint instead of a
  // token. The client bootstrap reads this key and selects Noise, exactly as
  // `?pair=` does in a browser; the daemon burns the secret on first use.
  if (parsed.kind === "direct") {
    rememberSecret(DIRECT_PAIRING_KEY, parsed.raw);
    window.dispatchEvent(new CustomEvent("rein-direct-pair", { detail: parsed.raw }));
    return null;
  }

  return { daemon: normaliseDaemon(parsed.daemon), token: parsed.token };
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
 * or the token actually changed.
 *
 * The daemon URL is a non-secret address and stays in the query string so a
 * reload boots against the right host. The token is written to the platform
 * secret store and never to `localStorage` or the URL.
 */
export async function commitPairing(pairing: Pairing): Promise<void> {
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

  if (!tokenChanged && !daemonChanged) return;

  url.searchParams.set("daemon", pairing.daemon);
  url.searchParams.delete("token");
  window.location.replace(url.toString());
}

async function coldStartThread(): Promise<void> {
  if (!internals) return;
  try {
    const urls = await internals.invoke<string[]>("deep_link_current");
    for (const raw of urls) {
      const thread = parseThreadUrl(raw);
      if (thread) {
        openThreadLink(thread);
        return;
      }
    }
  } catch {
    // Older shells may not expose the command; taps still work while warm.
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

async function coldStartPairing(): Promise<Pairing | null> {
  if (!internals) return null;
  try {
    const urls = await internals.invoke<string[]>("deep_link_current");
    for (const raw of urls) {
      try {
        const pairing = parsePairingUrl(raw);
        if (pairing) return pairing;
      } catch {
        // Keep looking: one malformed URL should not hide a good one.
      }
    }
  } catch {
    // Older shells may not expose the command; Add a computer still works.
  }
  return null;
}

function safeAreaStyle(): void {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="viewport"]');
  const content = meta?.getAttribute("content") ?? "width=device-width, initial-scale=1.0";
  if (meta && !/viewport-fit\s*=\s*cover/.test(content)) {
    meta.setAttribute("content", `${content.trim()}, viewport-fit=cover`);
  }

  const style = document.createElement("style");
  style.dataset.rein = "mobile-safe-area";
  // The page behind the app follows the system light/dark preference because
  // the Android status bar icons follow it too (MainActivity enables
  // edge-to-edge with the platform default styles), so the clock never
  // disappears into the background before the theme applies.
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
  // A tapped alert that cold-started the app names a thread; `watchDeepLinks`
  // ran first, so the link this reads is handled like any other tap.
  await coldStartThread();
  await openPendingPushTap();

  // Demo mode (ADR-069) runs on sample data: no pairing is read or stored, so
  // nothing from it can reach the real session.
  if (isDemoMode()) return;

  // 1. A warm link or a cold-start intent wins over stored state: the person
  //    just chose to pair with a specific daemon.
  const linked = (await coldStartPairing()) ?? currentQueryPairing();
  if (linked) {
    await commitPairing(linked);
    return;
  }

  // 2. A direct QR has no daemon token: `parsePairingUrl` stored the pairing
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
  if (!isMobileShell) return;
  watchDeepLinks();
  await boot();
}

/** A link that could not be used says why; the app behind it carries on. */
function linkFailed(error: unknown): void {
  pushToast({
    variant: "error",
    title: i18n.t("pairing:add.errors.linkFailed"),
    description: error instanceof Error ? error.message : String(error),
  });
}

function watchDeepLinks(): void {
  window.addEventListener("rein-deep-link", (event) => {
    const detail = (event as CustomEvent<unknown>).detail;
    if (!Array.isArray(detail)) return;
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
        // Connect and direct links are consumed inside `parsePairingUrl`
        // (the remote store and the client bootstrap pick them up); only a
        // daemon URL and token come back to be committed here.
        const pairing = parsePairingUrl(raw);
        if (pairing) {
          void commitPairing(pairing).catch(linkFailed);
          return;
        }
      } catch (error) {
        linkFailed(error);
        return;
      }
    }
  });
}
