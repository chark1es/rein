import type { TFunction } from "i18next";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  type ConnectionProblem,
  type ConnectionReason,
  problemAction,
  problemNeedsPerson,
} from "@/lib/client/connectionStatus";
import { absoluteTime } from "@/lib/format";
import { onClientChange } from "@/lib/store/appStore";
import { dismissToast, pushToast } from "@/lib/toast";
import { actionLabel, runConnectionAction } from "./ConnectionDetails";
import { connectionHeadline } from "./connectionCopy";
import { useConnectionProblem } from "./useConnectionProblem";

/** How long rein keeps reconnecting on its own before the phone says it can't. */
export const RECONNECT_TOAST_AFTER_MS = 10_000;

/** A fresh id for each toast this raises (see `PhoneReconnectToast`). */
let toastSeq = 0;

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
  parts.push(t("connection.toast.stillTrying"));
  return { title, description: parts.join(" · ") };
}

/**
 * The phone's word on a dropped connection (ADR-160). While rein reconnects
 * on its own the phone shows nothing; once it has not reconnected for
 * `RECONNECT_TOAST_AFTER_MS` one toast says so, with Retry now where
 * retrying helps. The toast goes away when the connection
 * comes back, and a Retry that fails says so again after the same wait. A
 * problem the person must fix (sign in, a refused device, waiting to be let
 * in, a client that stopped retrying) is not this toast's: the bar under the title says it, with its action.
 */
export function PhoneReconnectToast(): null {
  const { problem, name } = useConnectionProblem();
  const { t } = useTranslation("shell");
  const quiet = problem !== null && !problemNeedsPerson(problem) ? problem : null;

  // Another computer in front starts over: its outage is not the last one's,
  // and the last one's toast (and its Retry) must not stay up meanwhile.
  const [computer, setComputer] = useState(0);
  useEffect(() => onClientChange(() => setComputer((each) => each + 1)), []);

  // Count from when the link went down, or from when this problem first
  // appeared for one the client did not date, or from the last Retry.
  const firstSeen = useRef<number | null>(null);
  const seenComputer = useRef(computer);
  if (seenComputer.current !== computer) {
    seenComputer.current = computer;
    firstSeen.current = null;
  }
  if (quiet === null) firstSeen.current = null;
  else if (firstSeen.current === null) firstSeen.current = Date.now();
  const [retried, setRetried] = useState({ computer, at: 0 });
  const retriedAt = retried.computer === computer ? retried.at : 0;
  const since =
    quiet === null ? null : Math.max(quiet.downSince ?? firstSeen.current ?? 0, retriedAt);
  // `quiet` is always a problem rein is still retrying (one it stopped
  // retrying needs the person, and the bar says it with Retry now).
  const dueAt = since === null ? null : since + RECONNECT_TOAST_AFTER_MS;

  const [tick, setTick] = useState(0);
  const due = dueAt !== null && Date.now() >= dueAt;
  // `tick` re-arms a timer that fired a moment early.
  // biome-ignore lint/correctness/useExhaustiveDependencies: tick re-runs it on purpose
  useEffect(() => {
    if (dueAt === null || due) return;
    const timer = setTimeout(() => setTick((each) => each + 1), Math.max(0, dueAt - Date.now()));
    return () => clearTimeout(timer);
  }, [dueAt, due, tick]);

  // What is on screen: the toast's id, the outage it is for and the words it
  // says. Words that change (the network came back, so Retry now helps) put
  // up a new toast in its place rather than updating it, since Sonner merges
  // an update into the old toast's fields and would keep a stale action.
  const shown = useRef<{ id: string; outage: string; words: string } | null>(null);
  // The outage the person closed the toast for: it stays closed until the
  // next outage, a Retry, or another computer.
  const closedFor = useRef<string | null>(null);
  const takeDown = useCallback(() => {
    const current = shown.current;
    shown.current = null;
    if (current) dismissToast(current.id);
  }, []);

  useEffect(() => {
    const outage = since === null ? null : `${computer}:${since}`;
    if (quiet === null || outage === null || !due) {
      // Not yet due (another computer, or a Retry under way) or no longer needed.
      if (shown.current && shown.current.outage !== outage) takeDown();
      if (quiet === null) closedFor.current = null;
      return;
    }
    if (closedFor.current === outage) return;
    const { title, description } = toastWords(quiet, name, t);
    const action = problemAction(quiet);
    const label = action ? actionLabel(action, t) : null;
    const words = [title, description, label ?? ""].join("\u0000");
    if (shown.current?.outage === outage && shown.current.words === words) return;
    takeDown();
    toastSeq += 1;
    const id = `connection-reconnect:${toastSeq}`;
    shown.current = { id, outage, words };
    pushToast({
      id,
      variant: "error",
      ttlMs: Number.POSITIVE_INFINITY,
      title,
      ...(description ? { description } : {}),
      onDismiss: () => {
        // Only the person closing it: one this replaced or took down is no longer `shown`.
        if (shown.current?.id !== id) return;
        shown.current = null;
        closedFor.current = outage;
      },
      ...(action && label
        ? {
            action: {
              label,
              onClick: () => {
                setRetried({ computer, at: Date.now() });
                runConnectionAction(action);
              },
            },
          }
        : {}),
    });
  }, [quiet, due, since, computer, name, t, takeDown]);

  // Leaving the phone layout takes it down; StrictMode's replay puts it back.
  useEffect(
    () => () => {
      takeDown();
      closedFor.current = null;
    },
    [takeDown],
  );
  return null;
}
