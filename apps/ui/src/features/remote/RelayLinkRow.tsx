import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import type { RelayLinkStatus, ResponseBody } from "@/gen";
import { formatDateTime } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

/** How often the open settings page asks the daemon again. */
export const RELAY_STATUS_POLL_MS = 5_000;

/** An older daemon answers an unknown request with no reply; give up quickly. */
const RELAY_STATUS_TIMEOUT_MS = 5_000;

/**
 * Asks the connected daemon for its own relay link. `null` means there is no
 * answer to show: an older daemon that predates the request, or no daemon.
 */
export async function loadRelayStatus(): Promise<RelayLinkStatus | null> {
  // The client's request-to-answer map has no entry for this request yet, so
  // read the answer as any response and narrow it here.
  const response = (await getClient().request(
    { type: "get_relay_status" },
    { timeoutMs: RELAY_STATUS_TIMEOUT_MS },
  )) as ResponseBody;
  return response.type === "relay_status" ? response.status : null;
}

/**
 * Follows the daemon's relay link while the page is open. The first failure
 * hides the row for good (an older daemon); a later one keeps the last answer,
 * since the page already says when this device lost its daemon.
 */
export function useRelayLinkStatus(): RelayLinkStatus | null {
  const [status, setStatus] = useState<RelayLinkStatus | null>(null);
  useEffect(() => {
    let alive = true;
    let answered = false;
    let timer: ReturnType<typeof setInterval> | null = null;
    const ask = async () => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      try {
        const next = await loadRelayStatus();
        if (!alive) return;
        answered = true;
        setStatus(next);
      } catch {
        if (!alive || answered) return;
        if (timer) clearInterval(timer);
        timer = null;
      }
    };
    void ask();
    timer = setInterval(() => void ask(), RELAY_STATUS_POLL_MS);
    return () => {
      alive = false;
      if (timer) clearInterval(timer);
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

/** One quiet row: this computer's link to rein-connect (ADR-090). */
export function RelayLinkView({ status, now }: { status: RelayLinkStatus; now: number }) {
  const { t } = useTranslation("settings");
  if (status.state === "off") return null;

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
      detail = <Trans t={t} i18nKey="hosts.relayLink.notSignedInHint" components={{ code }} />;
      break;
    case "signed_out":
      tone = "danger";
      word = t("hosts.relayLink.signedOut");
      detail = <Trans t={t} i18nKey="hosts.relayLink.signedOutHint" components={{ code }} />;
      break;
    default: {
      word = t("hosts.relayLink.reconnecting");
      const reason = status.last_error
        ? status.last_error === "refused" && status.http_status
          ? t("hosts.relayLink.reason.refusedStatus", { status: status.http_status })
          : t(`hosts.relayLink.reason.${status.last_error}`)
        : t("hosts.relayLink.connecting");
      const next =
        status.next_retry_at && Date.parse(status.next_retry_at) > now
          ? ` ${t("hosts.relayLink.nextTry", { time: clock(status.next_retry_at, now) })}`
          : "";
      detail = `${reason}${next}`;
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
      </div>
    </div>
  );
}

/** The live row for Settings → Remote; renders nothing until the daemon answers. */
export function RelayLinkRow({ now }: { now: number }) {
  const status = useRelayLinkStatus();
  return status ? <RelayLinkView status={status} now={now} /> : null;
}
