/**
 * Native launch links, consumed once.
 *
 * The Tauri deep-link plugin keeps the link that opened the app: on Android
 * `getCurrent` answers with the launching intent's URL, and with each newer
 * intent's URL, for as long as the activity lives. A page reload does not end
 * the activity, so every reload (leaving demo mode, a commit that changes the
 * daemon address, the system restarting the renderer) would read the same
 * link again. Nor does process death end it: Android recreates the activity
 * from its original intent when the app is reopened from Recents, so a fresh
 * process reads the same link too. Acting on it again would store a direct
 * pairing whose one-time secret the daemon already burned, or replace a
 * computer the person has picked since.
 *
 * So a link read from the shell's launch state is acted on once. Boot passes
 * those links through {@link takeUndelivered}, which drops any already
 * delivered. A warm link (a `rein-deep-link` event while the app runs) is a
 * fresh delivery the person just made: it is always acted on, and recorded
 * with {@link markDelivered} so the launch state that now names it is not
 * news on the next start.
 *
 * A pairing link is the exception both ways: it only puts an offer on screen
 * (ADR-230), and it is recorded when the person answers that offer, not when
 * it is read. An app killed before the answer offers it again on its next
 * start; once answered, it stays answered.
 *
 * Two records keep this:
 *
 * - links that change stored state (pairings, sign-in callbacks) are kept in
 *   `localStorage`, which outlives the process, so a restore from Recents
 *   does not replay them;
 * - links that only open a thread are kept in `sessionStorage`, for the
 *   process's life: a reload does not reopen the thread, but the next alert
 *   for the same thread, tapped after the app was closed, still opens it.
 *
 * Links carry secrets (a one-time PSK, an access token, an authorization
 * code), and neither store ever sees a secret (ADR-038): only a short
 * fingerprint of each link is kept, the newest {@link LEDGER_LIMIT}.
 */

import { changeKey, textsIn } from "../sharedKey";

const LEDGER_KEY = "rein.deep-links.delivered";
/** Enough to cover every link a person still has in Recents. */
const LEDGER_LIMIT = 20;

type Store = "local" | "session";

/** Page-local fallbacks when a store is unavailable. */
const fallback: Record<Store, string[]> = { local: [], session: [] };

/**
 * Which record a link belongs in: `durable` is true for a link whose action
 * changes stored state, so it must not be replayed by a new process either.
 */
export type Durable = (link: string) => boolean;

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

function storage(store: Store): Storage {
  return store === "local" ? window.localStorage : window.sessionStorage;
}

function readLedger(store: Store): string[] {
  try {
    const raw = storage(store).getItem(LEDGER_KEY);
    if (raw === null) return fallback[store];
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((entry) => typeof entry === "string") : [];
  } catch {
    return fallback[store];
  }
}

/** Changes the record; a locked-down webview keeps the page-local one only. */
function changeLedger(store: Store, change: (entries: string[]) => string[]): void {
  const before = fallback[store];
  const next = (entries: string[]) => change(entries).slice(-LEDGER_LIMIT);
  fallback[store] = next(readLedger(store));
  changeKey(
    LEDGER_KEY,
    (stored) => JSON.stringify(next(stored === null ? before : textsIn(stored))),
    () => storage(store),
  );
}

/** Records links as delivered, so no later launch read hands them out again. */
export function markDelivered(links: readonly string[], durable: Durable): void {
  for (const store of ["local", "session"] as const) {
    const prints = links
      .filter((link) => durable(link) === (store === "local"))
      .map((link) => fingerprint(link));
    if (prints.length === 0) continue;
    // A link delivered again moves to the newest end, so the limit drops the
    // links seen longest ago.
    changeLedger(store, (entries) => [
      ...entries.filter((entry) => !prints.includes(entry)),
      ...new Set(prints),
    ]);
  }
}

/**
 * The launch links not delivered yet, recorded as delivered now. Whatever
 * happens to them next, a reload or a restored process does not bring them
 * back.
 *
 * A link `answered` says yes to is handed out but not recorded: it waits for
 * the person's answer, and its caller records it with {@link markDelivered}
 * once they give one (a pairing offer, ADR-230). Until then every start hands
 * it out again, so an app killed before the answer offers the link again
 * when it is reopened, cold, with the same link.
 */
export function takeUndelivered(
  links: readonly string[],
  durable: Durable,
  answered: (link: string) => boolean = () => false,
): string[] {
  const seen = new Set([...readLedger("local"), ...readLedger("session")]);
  const fresh = links.filter((link) => !seen.has(fingerprint(link)));
  markDelivered(
    fresh.filter((link) => !answered(link)),
    durable,
  );
  return fresh;
}
