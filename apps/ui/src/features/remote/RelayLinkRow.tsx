import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import type { RelayLinkStatus } from "@/gen";
import { outcomeUnknown, type ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { formatDateTime } from "@/lib/i18n";
import { getClient, onClientChange } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import type { ComputerSignInPhase } from "./computerSignIn";

/** How often the open settings page asks the daemon again. */
export const RELAY_STATUS_POLL_MS = 5_000;

/** The longest wait between attempts after the daemon did not answer. */
export const RELAY_STATUS_RETRY_MAX_MS = 60_000;

/** How long one request may wait for its answer. */
const RELAY_STATUS_TIMEOUT_MS = 5_000;

/** Daemon answers that mean it does not know the request: an older daemon. */
const UNSUPPORTED: ReadonlySet<string> = new Set([
  "invalid_request",
  "not_implemented",
  "unsupported",
]);

/** Asks the connected daemon (or `client`'s) for its own relay link. */
export async function loadRelayStatus(
  client: ReinClient = getClient(),
): Promise<RelayLinkStatus | null> {
  const response = await client.request(
    { type: "get_relay_status" },
    { timeoutMs: RELAY_STATUS_TIMEOUT_MS },
  );
  return response.type === "relay_status" ? response.status : null;
}

/**
 * Whether a failure is the daemon itself saying it does not know the request,
 * as opposed to a timeout or a dropped connection, which are worth retrying.
 */
export function isUnsupported(error: unknown): boolean {
  if (!(error instanceof ReinRequestError)) return false;
  if (outcomeUnknown(error)) return false;
  const fromClient = (error.proto as { client?: unknown }).client !== undefined;
  return !fromClient && UNSUPPORTED.has(error.proto.code);
}

/**
 * Follows the daemon's relay link while the page is open.
 *
 * A timeout or a dropped connection is retried, waiting longer each time up
 * to a minute, and keeps the last answer. Only the daemon saying it does not
 * know the request (an older daemon) hides the row for this client; a new
 * client (another machine, a reconnect) starts over.
 */
export function useRelayLinkStatus(): RelayLinkStatus | null {
  const [status, setStatus] = useState<RelayLinkStatus | null>(null);
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let failures = 0;
    let unsupported = false;
    let round = 0;
    const schedule = (ms: number) => {
      if (timer) clearTimeout(timer);
      timer = alive && !unsupported ? setTimeout(() => void ask(), ms) : null;
    };
    const ask = async () => {
      const mine = ++round;
      if (typeof document !== "undefined" && document.visibilityState === "hidden") {
        schedule(RELAY_STATUS_POLL_MS);
        return;
      }
      try {
        const next = await loadRelayStatus();
        if (!alive || mine !== round) return;
        failures = 0;
        setStatus(next);
        schedule(RELAY_STATUS_POLL_MS);
      } catch (error) {
        if (!alive || mine !== round) return;
        if (isUnsupported(error)) {
          unsupported = true;
          setStatus(null);
          schedule(0);
          return;
        }
        failures += 1;
        schedule(Math.min(RELAY_STATUS_POLL_MS * 2 ** (failures - 1), RELAY_STATUS_RETRY_MAX_MS));
      }
    };
    const stop = onClientChange(() => {
      // Another daemon, or the same one again: nothing learnt so far holds.
      failures = 0;
      unsupported = false;
      setStatus(null);
      schedule(0);
    });
    void ask();
    return () => {
      alive = false;
      stop();
      if (timer) clearTimeout(timer);
    };
  }, []);
  return status;
}

/** A clock time, with the date when it is not today. */
function clock(iso: string, now: number): string {
  const then = new Date(iso);
  const today = new Date(now).toDateString() === then.toDateString();
  return formatDateTime(
    then,
    today ? { timeStyle: "short" } : { dateStyle: "medium", timeStyle: "short" },
  );
}

const code = <span className="q-mono" />;

/** The sign-in command, with the rein-connect URL when one is known. */
function loginCommand(url: string | null | undefined): string | null {
  const trimmed = url?.trim().replace(/\/+$/, "");
  return trimmed ? `reind login --connect ${trimmed}` : null;
}

/**
 * What the desktop can do about its own computer's sign-in (ADR-096): present
 * only when this app is the signed-in desktop on its local daemon.
 */
export type RelayLinkSignIn = {
  phase: ComputerSignInPhase;
  /** Signs this computer in to the app's account. */
  onMakeReachable: () => void;
  /** Moves this computer from another account or rein-connect to the app's. */
  onSwitch: () => void;
};

/** A host name for a rein-connect URL, or the URL when it has none. */
function hostOf(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

/**
 * One quiet row: this computer's link to rein-connect (ADR-090).
 *
 * `connectUrl` is this app's own rein-connect, the fallback for the sign-in
 * command when the daemon knows none. `signIn` lets the signed-in desktop
 * make its computer reachable itself; the command stays as quieter help.
 */
export function RelayLinkView({
  status,
  now,
  connectUrl,
  signIn: controls,
  onPair,
  accountTrusted = false,
}: {
  status: RelayLinkStatus;
  now: number;
  connectUrl?: string | null | undefined;
  signIn?: RelayLinkSignIn | null | undefined;
  /** Opens the pairing code, offered once this app made the computer reachable. */
  onPair?: (() => void) | undefined;
  /**
   * rein-connect vouches for this computer to the account's devices
   * (ADR-097), so they reach it without a code. Only then does the row say so.
   */
  accountTrusted?: boolean | undefined;
}) {
  const { t } = useTranslation("settings");
  if (status.state === "off") return null;
  const command = loginCommand(status.connect_url ?? connectUrl);
  const signIn = (key: "notSignedInHint" | "signedOutHint" | "commandHint") =>
    command ? (
      <Trans t={t} i18nKey={`hosts.relayLink.${key}`} values={{ command }} components={{ code }} />
    ) : (
      <Trans t={t} i18nKey={`hosts.relayLink.${key}NoUrl`} components={{ code }} />
    );
  const phase = controls?.phase ?? null;
  const unlinked = status.state === "not_signed_in" || status.state === "signed_out";

  let tone: "on" | "off" | "danger" = "off";
  let word: string;
  let detail: React.ReactNode;
  switch (status.state) {
    case "connected":
      tone = "on";
      word = status.connected_since
        ? t("hosts.relayLink.connectedSince", { time: clock(status.connected_since, now) })
        : t("hosts.relayLink.connected");
      detail = t("hosts.relayLink.hint");
      break;
    case "not_signed_in":
      word = t("hosts.relayLink.notSignedIn");
      detail = signIn("notSignedInHint");
      break;
    case "signed_out":
      tone = "danger";
      word = t("hosts.relayLink.signedOut");
      detail = signIn("signedOutHint");
      break;
    default: {
      // A first dial has nothing to recover from yet.
      word =
        status.last_error || status.attempts > 0
          ? t("hosts.relayLink.reconnecting")
          : t("hosts.relayLink.connectingTitle");
      const reason = status.last_error
        ? status.last_error === "refused" && status.http_status
          ? t("hosts.relayLink.reason.refusedStatus", { status: status.http_status })
          : // A newer daemon may name a reason this app does not know yet.
            t(`hosts.relayLink.reason.${status.last_error}`, {
              defaultValue: t("hosts.relayLink.reason.unknown"),
            })
        : t("hosts.relayLink.connecting");
      const next =
        status.next_retry_at && Date.parse(status.next_retry_at) > now
          ? ` ${t("hosts.relayLink.nextTry", { time: clock(status.next_retry_at, now) })}`
          : "";
      detail = `${reason}${next}`;
    }
  }

  // The desktop's own sign-in of this computer takes over the words while it
  // has something to say; an older daemon or relay keeps the command above.
  let action: { label: string; run: () => void } | null = null;
  if (controls && phase) {
    const help = <span className="q-muted"> {signIn("commandHint")}</span>;
    // rein-connect refused the session this computer holds (it was removed
    // under Devices, or its sign-in ran out): there is nothing left to
    // protect, so the button signs it in again over that session.
    const makeReachable =
      status.state === "signed_out" ? controls.onSwitch : controls.onMakeReachable;
    switch (phase.kind) {
      case "working":
        if (status.state !== "connected") {
          word = t("hosts.relayLink.connectingTitle");
          detail = t("hosts.relayLink.making");
        }
        break;
      case "reachable":
        if (status.state === "connected") {
          const reachable = accountTrusted
            ? t("hosts.relayLink.reachableAccount")
            : t("hosts.relayLink.reachable");
          // The next step for a phone, as a quiet link: a pairing code for
          // this computer.
          detail = onPair ? (
            <>
              {reachable}{" "}
              <button type="button" className="q-link" onClick={onPair}>
                {t("hosts.relayLink.pairPhone")}
              </button>
            </>
          ) : (
            reachable
          );
        }
        break;
      case "failed":
        if (status.state !== "connected") {
          detail = (
            <>
              {t(`hosts.relayLink.failed.${phase.reason}`, {
                defaultValue: t("hosts.relayLink.failed.unreachable"),
              })}
              {help}
            </>
          );
          action = { label: t("hosts.relayLink.makeReachable"), run: makeReachable };
        }
        break;
      case "elsewhere":
        detail =
          phase.conflict === "different_account"
            ? t("hosts.relayLink.elsewhereAccount")
            : t("hosts.relayLink.elsewhereRelay", { host: hostOf(phase.connectUrl) });
        action = {
          label:
            phase.conflict === "different_account"
              ? t("hosts.relayLink.useThisAccount")
              : t("hosts.relayLink.signInHere"),
          run: controls.onSwitch,
        };
        break;
      case "idle":
        if (unlinked) {
          detail = (
            <>
              {t("hosts.relayLink.notReachable")}
              {help}
            </>
          );
          action = { label: t("hosts.relayLink.makeReachable"), run: makeReachable };
        }
        break;
      case "unsupported":
        break;
    }
  }

  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("hosts.relayLink.title")}</div>
        <div className="s">{detail}</div>
      </div>
      <div className="ctl">
        <span className={cn("q-health", tone === "danger" && "q-danger")}>
          <span className={cn("q-dot", tone === "danger" ? "off bad" : tone)} aria-hidden />
          {word}
        </span>
        {action ? (
          <button type="button" className="q-btn secondary sm" onClick={action.run}>
            {action.label}
          </button>
        ) : null}
      </div>
    </div>
  );
}

/** The live row for Settings → Remote; renders nothing until the daemon answers. */
export function RelayLinkRow({
  now,
  connectUrl,
  signIn,
  onPair,
  accountTrusted,
}: {
  now: number;
  connectUrl?: string | null | undefined;
  signIn?: RelayLinkSignIn | null | undefined;
  onPair?: (() => void) | undefined;
  accountTrusted?: boolean | undefined;
}) {
  const status = useRelayLinkStatus();
  return status ? (
    <RelayLinkView
      status={status}
      now={now}
      connectUrl={connectUrl}
      signIn={signIn}
      onPair={onPair}
      accountTrusted={accountTrusted}
    />
  ) : null;
}
