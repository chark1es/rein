import type { TFunction } from "i18next";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  type ConnectionProblem,
  type ConnectionReason,
  problemAction,
  problemNeedsPerson,
} from "@/lib/client/connectionStatus";
import { absoluteTime } from "@/lib/format";
import { dismissToast, pushToast } from "@/lib/toast";
import { actionLabel, runConnectionAction } from "./ConnectionDetails";
import { connectionHeadline } from "./connectionCopy";
import { useConnectionProblem } from "./useConnectionProblem";

/** How long rein keeps reconnecting on its own before the phone says it can't. */
export const RECONNECT_TOAST_AFTER_MS = 10_000;

/**
 * One toast per outage (and per Retry): Sonner keeps a dismissed toast's
 * fields under its id, so reusing one id could carry an old Retry over.
 */
function toastId(since: number): string {
  return `connection-reconnect:${since}`;
}

/** Reasons whose headline says more than "can't reconnect" does. */
const TELLING: ReadonlySet<ConnectionReason> = new Set([
  "network",
  "relay_unavailable",
  "host_offline",
]);

function toastWords(
  problem: ConnectionProblem,
  name: string | null,
  t: TFunction<"shell">,
): { title: string; description: string } {
  const title = name ? t("connection.toast.title", { name }) : t("connection.toast.titleUnnamed");
  const parts: string[] = [];
  if (TELLING.has(problem.reason)) parts.push(connectionHeadline(problem, name, t));
  if (problem.offlineSince !== null) {
    parts.push(
      t("connection.offlineSince", {
        time: absoluteTime(new Date(problem.offlineSince).toISOString()),
      }),
    );
  }
  if (problem.retrying) parts.push(t("connection.toast.stillTrying"));
  return { title, description: parts.join(" · ") };
}

/**
 * The phone's word on a dropped connection (ADR-160). While rein reconnects
 * on its own the phone shows nothing; once it has not reconnected for
 * `RECONNECT_TOAST_AFTER_MS` (or has stopped trying) one toast says so, with
 * Retry now where retrying helps. The toast goes away when the connection
 * comes back, and a Retry that fails says so again after the same wait. A
 * problem the person must fix (sign in, a refused device, waiting to be let
 * in) is not this toast's: the bar under the title says it, with its action.
 */
export function PhoneReconnectToast(): null {
  const { problem, name } = useConnectionProblem();
  const { t } = useTranslation("shell");
  const quiet = problem !== null && !problemNeedsPerson(problem) ? problem : null;

  // Count from when the link went down, or from when this problem first
  // appeared for one the client did not date, or from the last Retry.
  const firstSeen = useRef<number | null>(null);
  if (quiet === null) firstSeen.current = null;
  else if (firstSeen.current === null) firstSeen.current = Date.now();
  const [retriedAt, setRetriedAt] = useState(0);
  const since =
    quiet === null ? null : Math.max(quiet.downSince ?? firstSeen.current ?? 0, retriedAt);
  // A client that stopped retrying will not reconnect on its own: say so now.
  const dueAt =
    quiet === null || since === null
      ? null
      : quiet.retrying
        ? since + RECONNECT_TOAST_AFTER_MS
        : since;

  const [, setTick] = useState(0);
  const due = dueAt !== null && Date.now() >= dueAt;
  useEffect(() => {
    if (dueAt === null || due) return;
    const timer = setTimeout(() => setTick((tick) => tick + 1), Math.max(0, dueAt - Date.now()));
    return () => clearTimeout(timer);
  }, [dueAt, due]);

  // The outage (by its start) the toast was raised for; null while none is up.
  const shownFor = useRef<number | null>(null);
  useEffect(() => {
    if (quiet === null) {
      if (shownFor.current !== null) dismissToast(toastId(shownFor.current));
      shownFor.current = null;
      return;
    }
    if (!due || since === null || shownFor.current === since) return;
    // A Retry that failed replaces its outage's toast if that is still up.
    if (shownFor.current !== null) dismissToast(toastId(shownFor.current));
    shownFor.current = since;
    const { title, description } = toastWords(quiet, name, t);
    const action = problemAction(quiet);
    const label = actionLabel(action, t);
    pushToast({
      id: toastId(since),
      variant: "error",
      ttlMs: Number.POSITIVE_INFINITY,
      title,
      ...(description ? { description } : {}),
      ...(action && label
        ? {
            action: {
              label,
              onClick: () => {
                setRetriedAt(Date.now());
                runConnectionAction(action);
              },
            },
          }
        : {}),
    });
  }, [quiet, due, since, name, t]);

  useEffect(
    () => () => {
      if (shownFor.current !== null) dismissToast(toastId(shownFor.current));
    },
    [],
  );
  return null;
}
