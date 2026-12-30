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
 *   in debug builds only, from this screen or as the deep link
 *   `scripts/mobile-android.sh run` launches its debug APK with.
 *
 * A pairing link opened from outside the app (a deep link) is not acted on
 * here directly: it is offered first (`lib/platform/linkOffer.ts`, ADR-230),
 * and only the person's yes hands it to `applyAddInput`.
 *
 * `readAddInput` classifies, with the decoders the pairing itself uses for
 * the shapes it can check without the network; `applyAddInput` acts on the
 * result. Nothing stored (the computer in use, a direct pairing, a token)
 * changes until the value has been fully decoded.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { forgetDirectPairing, pinnedDaemonKey } from "@/lib/client/secure";
import { i18n } from "@/lib/i18n";
import { isAppProtocol } from "@/lib/legacy";
import { dismissLinkOffer } from "@/lib/platform/linkOffer";
import { commitPairing, normaliseDaemon, readDirectLink } from "@/lib/platform/mobile";
import { parsePairingUrl as classifyPairingUrl } from "@/lib/platform/pairingUrl";
import { DEV_CONNECT } from "@/lib/platform/phoneStart";
import { setSecret } from "@/lib/platform/secrets";
import { forgetBehind, replaceRoute } from "@/lib/router";
import { navigate } from "@/lib/store/appStore";
import { isLeftOver, leaveReplacedPairing } from "@/lib/store/cache/instance";
import { formatShortCode, isCompleteShortCode } from "./pairingScopes";
import { pairByCode, pairMachine, parseConnectPairing, restartOnOwnWayIn } from "./remoteStore";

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
    if (target.kind === "connect") {
      // The claim's own decoder: a link it would refuse is refused here.
      return parseConnectPairing(target.raw)
        ? { kind: "connect", raw: target.raw }
        : { kind: "invalid", reason: "notPairingLink" };
    }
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
 * Leaves Add a computer for home, replacing its history entry: home's
 * connection line shows the new computer coming up, and Back does not return
 * to a screen whose job is done. A reload after this starts on home too.
 */
export function handOffHome(): void {
  replaceRoute({ kind: "inbox" });
  navigate({ kind: "inbox" }, { root: true });
}

/**
 * Demo mode (ADR-069) keeps nothing: its storage is put back when it ends,
 * but a pairing lives in the Keychain or Keystore, which the demo does not
 * snapshot. So the demo refuses to write one rather than leak it into the
 * real session.
 */
function refuseInDemo(): void {
  if (isDemoMode()) throw new Error(i18n.t("shell:demo.unavailable"));
}

/**
 * Stores a direct pairing and connects to it, on home.
 *
 * The link passes the one gate first (`readDirectLink`: the keys and the
 * endpoint, exactly as the transport reads them): a truncated key, a missing
 * secret or an address that cannot be dialed is refused here, with the
 * computer in use untouched. Then the person's choice wins: a rein-connect
 * machine in use gives way, and the client is rebuilt in place on the new
 * pairing (no page reload, so nothing is read again from the launch link).
 */
export async function adoptDirectPairing(raw: string): Promise<void> {
  refuseInDemo();
  const link = await readDirectLink(raw);
  // The pairing it replaces takes its saved threads with it (ADR-094). What the
  // person wrote for it and did not send or save is offered from here on (ADR-323).
  const replaced = pinnedDaemonKey();
  if (replaced !== null) await leaveReplacedPairing(`paired:${replaced}`);
  await setSecret(DIRECT_PAIRING_KEY, link.raw);
  // A link offered earlier was measured against the computer this replaces:
  // it goes, rather than later replacing this one under an old description.
  dismissLinkOffer();
  // The pairing comes to the front on a client rebuilt to read it, which
  // selects Noise; the account's computers stay connected (ADR-115).
  restartOnOwnWayIn();
  handOffHome();
}

/**
 * Stores a daemon URL and access token (debug builds) and restarts on it, on
 * home. Every other computer gives way: a rein-connect machine in use, and a
 * direct pairing, which boot would otherwise still prefer (a pinned daemon
 * selects the encrypted transport).
 */
export async function adoptDaemon(daemon: string, token: string): Promise<void> {
  refuseInDemo();
  const pairing = { daemon: normaliseDaemon(daemon), token };
  await forgetDirectPairing();
  // That rebuilds the client; the commit then reloads if the address or token
  // changed, from home.
  restartOnOwnWayIn();
  replaceRoute({ kind: "inbox" });
  // Outlives the reload, which never reaches `handOffHome`.
  forgetBehind();
  await commitPairing(pairing);
  // Nothing changed, so nothing reloads: go home on this page.
  handOffHome();
}

/**
 * Acts on a classified value. A rein-connect link or code ends on home when
 * the account vouches for its computer (ADR-097), else on the code check
 * (`/pairing`) or an error in the remote store; a direct pairing and a
 * daemon URL restart the app on home with that computer. Throws a worded
 * error for a daemon URL that does not parse, or a pairing in demo mode or in a
 * window left over from a session that ended in another one.
 */
export async function applyAddInput(input: AddInput): Promise<void> {
  // The pairing it replaces could not take what is stored of it along (ADR-321).
  const replacesPairing = input.kind === "direct" || input.kind === "daemon";
  if (replacesPairing && isLeftOver()) throw new Error(i18n.t("shell:leftOver.description"));
  switch (input.kind) {
    case "connect":
      if (await pairMachine(input.raw)) handOffHome();
      return;
    case "code":
      if (await pairByCode(input.code)) handOffHome();
      return;
    case "direct":
      await adoptDirectPairing(input.raw);
      return;
    case "daemon":
      await adoptDaemon(input.daemon, input.token);
      return;
    default:
      return;
  }
}
