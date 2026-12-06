/**
 * What the Add a computer screen does with a scanned QR or pasted text
 * (ADR-083).
 *
 * One field takes every shape a computer can hand this phone:
 *
 * - `rein://pair?c=&m=` — a rein-connect pairing (`remoteStore.pairMachine`);
 * - `rein://pair?e=&d=&p=` — a direct LAN/Tailscale pairing from
 *   `reind pair --direct`, which needs no account;
 * - `ABCD-EFGH` — the 8-character code shown under a rein-connect QR
 *   (`remoteStore.pairByCode`, which needs rein-connect sign-in);
 * - `rein://connect?daemon=&token=` — a daemon URL and access token, accepted
 *   from this screen in debug builds only. Release builds still take it as a
 *   deep link, which is how `scripts/mobile-android.sh run` launches.
 *
 * `readAddInput` only classifies; `applyAddInput` acts on the result.
 */

import { clearActiveRemote } from "@/features/remote/active";
import { isAppProtocol } from "@/lib/legacy";
import { commitPairing, normaliseDaemon } from "@/lib/platform/mobile";
import { parsePairingUrl as classifyPairingUrl } from "@/lib/platform/pairingUrl";
import { DEV_CONNECT } from "@/lib/platform/phoneStart";
import { setSecret } from "@/lib/platform/secrets";
import { formatShortCode, isCompleteShortCode } from "./pairingScopes";
import { forgetMachine, pairByCode, pairMachine } from "./remoteStore";

const DIRECT_PAIRING_KEY = "rein.secure.pairing-uri";

export type AddInput =
  | { kind: "empty" }
  | { kind: "code"; code: string }
  | { kind: "connect"; raw: string }
  | { kind: "direct"; raw: string }
  | { kind: "daemon"; daemon: string; token: string }
  | {
      kind: "invalid";
      /** Words live in `pairing:add.errors.*`. */
      reason: "notPairingLink" | "daemonLinkDevOnly" | "missingDaemonOrToken" | "notCode";
    };

function looksLikeLink(text: string): boolean {
  const scheme = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(text)?.[1];
  return scheme !== undefined && isAppProtocol(`${scheme}:`);
}

/** Classifies one scanned or pasted value. */
export function readAddInput(raw: string, devConnect = DEV_CONNECT): AddInput {
  const text = raw.trim();
  if (text.length === 0) return { kind: "empty" };

  if (looksLikeLink(text)) {
    let target: ReturnType<typeof classifyPairingUrl>;
    try {
      target = classifyPairingUrl(text);
    } catch {
      // A daemon link that lost its token on the way.
      return { kind: "invalid", reason: "missingDaemonOrToken" };
    }
    if (!target || target.kind === "oidc") return { kind: "invalid", reason: "notPairingLink" };
    if (target.kind === "connect") return { kind: "connect", raw: target.raw };
    if (target.kind === "direct") return { kind: "direct", raw: target.raw };
    return devConnect
      ? { kind: "daemon", daemon: target.daemon, token: target.token }
      : { kind: "invalid", reason: "daemonLinkDevOnly" };
  }

  // Anything else is read as the typed code; spaces and a missing hyphen are
  // forgiven, the server does the real validation.
  if (/^[0-9A-Za-z\s-]+$/.test(text) && isCompleteShortCode(text)) {
    return { kind: "code", code: formatShortCode(text) };
  }
  return { kind: "invalid", reason: /^[a-z]+:\/\//i.test(text) ? "notPairingLink" : "notCode" };
}

/**
 * Stores a direct pairing and restarts on it.
 *
 * The person chose this computer, so a rein-connect machine in use gives way;
 * the transport is picked when the page starts, so the page reloads. The
 * write is awaited first: the next page's synchronous boot read would not see
 * this page's memory cache.
 */
export async function adoptDirectPairing(raw: string): Promise<void> {
  clearActiveRemote();
  await setSecret(DIRECT_PAIRING_KEY, raw);
  window.location.reload();
}

/**
 * Acts on a classified value. A rein-connect link or code ends on the code
 * check (`/pairing`) or an error in the remote store; a direct pairing and a
 * daemon URL restart the app on that computer. Throws a worded error for a
 * daemon URL that does not parse.
 */
export async function applyAddInput(input: AddInput): Promise<void> {
  switch (input.kind) {
    case "connect":
      await pairMachine(input.raw);
      return;
    case "code":
      await pairByCode(input.code);
      return;
    case "direct":
      await adoptDirectPairing(input.raw);
      return;
    case "daemon": {
      const pairing = { daemon: normaliseDaemon(input.daemon), token: input.token };
      // A rein-connect machine in use gives way first (that rebuilds the
      // client); the commit then reloads if the address or token changed.
      forgetMachine();
      await commitPairing(pairing);
      return;
    }
    default:
      return;
  }
}
