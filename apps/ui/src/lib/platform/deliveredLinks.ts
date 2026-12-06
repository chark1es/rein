/**
 * Native deep links, consumed once per delivery.
 *
 * The Tauri deep-link plugin keeps the link that opened the app: on Android
 * `getCurrent` answers with the launching intent's URL, and with each newer
 * intent's URL, for as long as the activity lives. A page reload does not end
 * the activity, so every reload (leaving demo mode, a commit that changes the
 * daemon address, the system restarting the renderer) would read the same
 * link again and act on it again: a direct pairing whose one-time secret the
 * daemon already burned, or a computer the person has since replaced.
 *
 * So each link is acted on once. Boot asks the shell for its links through
 * {@link takeUndelivered}, which drops any this activity already delivered,
 * and a warm link (pushed as a `rein-deep-link` event) is recorded with
 * {@link markDelivered} so its later `getCurrent` answer is not news either.
 *
 * The record lives in `sessionStorage`, which has the webview's lifetime: it
 * survives reloads and is gone when the app is started afresh, exactly when
 * the plugin forgets its link too. Links carry secrets (a one-time PSK, an
 * access token), and `sessionStorage` never sees a secret (ADR-038), so only
 * a short fingerprint of each link is kept.
 */

const LEDGER_KEY = "rein.deep-links.delivered";
/** Enough for any session; the oldest fingerprints go first. */
const LEDGER_LIMIT = 32;

/** A page-local fallback when `sessionStorage` is unavailable. */
let fallback: string[] = [];

/**
 * A 53-bit FNV-style fingerprint (cyrb53). Equality is all it is used for,
 * and it reveals nothing useful about a link's secret.
 */
export function fingerprint(link: string): string {
  let h1 = 0xdeadbeef;
  let h2 = 0x41c6ce57;
  for (let index = 0; index < link.length; index += 1) {
    const code = link.charCodeAt(index);
    h1 = Math.imul(h1 ^ code, 2654435761);
    h2 = Math.imul(h2 ^ code, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return (4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(36);
}

function readLedger(): string[] {
  try {
    const raw = window.sessionStorage.getItem(LEDGER_KEY);
    if (raw === null) return fallback;
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((entry) => typeof entry === "string") : [];
  } catch {
    return fallback;
  }
}

function writeLedger(entries: string[]): void {
  const kept = entries.slice(-LEDGER_LIMIT);
  fallback = kept;
  try {
    window.sessionStorage.setItem(LEDGER_KEY, JSON.stringify(kept));
  } catch {
    // A locked-down webview keeps the page-local record only.
  }
}

/** Records links as delivered, so no later read hands them out again. */
export function markDelivered(links: readonly string[]): void {
  const ledger = readLedger();
  const next = [...ledger];
  for (const link of links) {
    const print = fingerprint(link);
    if (!next.includes(print)) next.push(print);
  }
  if (next.length !== ledger.length) writeLedger(next);
}

/**
 * The links this activity has not delivered yet, recorded as delivered now.
 * Whatever happens to them next, a reload does not bring them back.
 */
export function takeUndelivered(links: readonly string[]): string[] {
  const ledger = readLedger();
  const fresh = links.filter((link) => !ledger.includes(fingerprint(link)));
  markDelivered(fresh);
  return fresh;
}
