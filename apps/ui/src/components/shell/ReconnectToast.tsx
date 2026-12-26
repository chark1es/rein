import type { TFunction } from "i18next";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { APP_RESUMED_EVENT } from "@/lib/client/client";
import {
  type ConnectionProblem,
  type ConnectionReason,
  problemAction,
  problemNeedsPerson,
} from "@/lib/client/connectionStatus";
import { absoluteTime } from "@/lib/format";
import { onClientChange, useApp } from "@/lib/store/appStore";
import { dismissToast, progressToast, pushToast } from "@/lib/toast";
import { actionLabel, runConnectionAction } from "./ConnectionDetails";
import { connectionHeadline, savedThreadsLine, savedThreadsPart } from "./connectionCopy";
import {
  isReconnecting,
  RECONNECT_GRACE_MS,
  useConnectionProblem,
  useDeadline,
  useReconnectGrace,
  useSavedAt,
  useSince,
} from "./useConnectionProblem";

/** How long rein keeps reconnecting on its own before the phone says it can't. */
export const RECONNECT_TOAST_AFTER_MS = RECONNECT_GRACE_MS;

/** How long connecting takes before a toast says so: most are over sooner. */
export const LOADING_TOAST_AFTER_MS = 3_000;

/** A wait timer this much later than planned means the device slept. */
const LATE_TIMER_MS = 3_000;

/** A fresh id for each toast raised here (see `PhoneReconnectToast`). */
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
  savedAt: number | null,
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
  if (savedAt !== null) parts.push(savedThreadsPart(savedAt, t));
  parts.push(t("connection.toast.stillTrying"));
  return { title, description: parts.join(" · ") };
}

/**
 * The one toast that says rein is connecting, while `since` is set and past
 * `LOADING_TOAST_AFTER_MS`. Sonner's loading toast has no close button; it
 * goes away on its own when the link is up or a failure takes over.
 */
function useLoadingToast(since: number | null, name: string | null, threadsOnScreen: boolean) {
  const { t } = useTranslation("shell");
  // Only a link that was up before is being brought back; a first dial that
  // failed has a `downSince` too.
  const again = useApp((state) => state.connection.lastConnectedAt !== null);
  const savedAt = useSavedAt();
  const due = useDeadline(since === null ? null : since + LOADING_TOAST_AFTER_MS);
  const key = again ? "reconnecting" : "connecting";
  const title = !due
    ? null
    : name
      ? t(`connection.toast.${key}`, { name })
      : t(`connection.toast.${key}Unnamed`);
  const description = threadsOnScreen && savedAt !== null ? savedThreadsLine(savedAt, t) : null;

  const shown = useRef<{ id: string; described: boolean } | null>(null);
  const takeDown = useCallback(() => {
    const current = shown.current;
    shown.current = null;
    if (current) dismissToast(current.id);
  }, []);
  useEffect(() => {
    if (title === null) {
      takeDown();
      return;
    }
    // New words update it in place. Sonner would keep a description that went
    // away, so losing one puts up a new toast.
    const described = description !== null;
    if (shown.current?.described && !described) takeDown();
    if (shown.current === null) {
      toastSeq += 1;
      shown.current = { id: `connection-loading:${toastSeq}`, described };
    }
    shown.current.described = described;
    progressToast(shown.current.id, {
      title,
      ...(description === null ? {} : { description }),
    });
  }, [title, description, takeDown]);
  useEffect(() => takeDown, [takeDown]);
}

/**
 * The desktop's word that rein is connecting: a first connect with saved
 * threads on screen (without them the skeletons show it), or a dropped link
 * rein is still bringing back. After `RECONNECT_GRACE_MS` the banner takes
 * over, with its Details and Retry now. The banner runs the connection
 * hook's effects.
 */
export function DesktopReconnectToast({ threadsOnScreen }: { threadsOnScreen: boolean }): null {
  const { problem, name } = useConnectionProblem({ effects: false });
  const reconnecting = useReconnectGrace(problem);
  const savedAt = useSavedAt();
  const online = useApp((state) => state.connection.status === "online");
  const downSince = useApp((state) => state.connection.downSince ?? null);
  const loading = !online && (problem === null ? savedAt !== null : reconnecting);
  useLoadingToast(useSince(loading, downSince), name, threadsOnScreen);
  return null;
}

/**
 * What outlives the toast's component, which unmounts while a turned phone is
 * wider than the phone layout: which computer is in front, the outage the
 * person closed the toast for, and when the wait last started over (a Retry,
 * or a bar handing a problem back to rein's own retrying).
 */
const memory = {
  computer: 0,
  closedFor: null as string | null,
  restarted: { computer: 0, at: 0 },
};
const watchers = new Set<() => void>();
let listening = false;

/** The wait starts over now, for the computer in front. */
function restart(): void {
  memory.restarted = { computer: memory.computer, at: Date.now() };
  for (const each of [...watchers]) each();
}

/**
 * Calls `onChange` whenever another computer comes to the front or the wait
 * starts over. Coming back to the foreground, the app resuming and the network
 * returning each start it over: the link went down before the phone slept,
 * and the client gets its own fresh try first, so a resume never flashes the
 * toast. These listen in the capture phase on `window`, ahead of the
 * client's own listeners, so no render sees the old start time first.
 */
function watch(onChange: () => void): () => void {
  if (!listening && typeof window !== "undefined") {
    listening = true;
    // Another computer gets its own fresh wait, even one already down a while.
    onClientChange(() => {
      memory.computer += 1;
      memory.closedFor = null;
      restart();
    });
    window.addEventListener(
      "visibilitychange",
      () => {
        if (document.visibilityState === "visible") restart();
      },
      true,
    );
    window.addEventListener(APP_RESUMED_EVENT, restart, true);
    window.addEventListener("online", restart, true);
  }
  watchers.add(onChange);
  return () => {
    watchers.delete(onChange);
  };
}

/** Forgets `memory`, for tests that each start a fresh outage. */
export function forgetReconnectToast(): void {
  memory.closedFor = null;
  memory.restarted = { computer: memory.computer, at: 0 };
}

/**
 * The phone's word on a dropped connection (ADR-160). A blip shows nothing;
 * after `LOADING_TOAST_AFTER_MS` a loading toast says rein is connecting, and
 * once it has not reconnected for `RECONNECT_TOAST_AFTER_MS` an error toast
 * takes its place, with Retry now where retrying helps. The toast goes away when the connection comes back, and a
 * Retry that fails says so again after the same wait. A problem the person
 * must fix (sign in, a refused device, waiting to be let in, a client that
 * stopped retrying) is not this toast's: the bar under the title says it,
 * with its action.
 *
 * On the phone this is the one reader of `useConnectionProblem` that runs its
 * effects (presence re-reads, the wake when the computer is back); the bar
 * and the banner pass `effects: false`.
 */
export function PhoneReconnectToast({
  threadsOnScreen = true,
}: {
  threadsOnScreen?: boolean;
}): null {
  const { problem, name } = useConnectionProblem();
  const { t } = useTranslation("shell");
  const needsPerson = problem !== null && problemNeedsPerson(problem);
  const quiet = problem !== null && !needsPerson ? problem : null;

  // Another computer in front starts over: its outage is not the last one's,
  // and the last one's toast (and its Retry) must not stay up meanwhile.
  const [computer, setComputer] = useState(memory.computer);
  const [, setRestarts] = useState(0);
  useEffect(() => {
    setComputer(memory.computer);
    return watch(() => {
      setComputer(memory.computer);
      setRestarts((each) => each + 1);
    });
  }, []);

  // A problem the bar handed back (its Retry set a stopped client going
  // again) waits from now, not from when the link went down long ago.
  const hadBar = useRef(needsPerson);
  if (hadBar.current && quiet !== null) memory.restarted = { computer, at: Date.now() };
  hadBar.current = needsPerson;

  // Count from when the link went down, or from when this problem first
  // appeared for one the client did not date, or from the last restart.
  const firstSeen = useRef<number | null>(null);
  const seenComputer = useRef(computer);
  if (seenComputer.current !== computer) {
    seenComputer.current = computer;
    firstSeen.current = null;
  }
  if (quiet === null) firstSeen.current = null;
  else if (firstSeen.current === null) firstSeen.current = Date.now();
  const restartedAt = memory.restarted.computer === computer ? memory.restarted.at : 0;
  // When this outage began; a closed toast is closed for all of it.
  const start = quiet === null ? null : (quiet.downSince ?? firstSeen.current ?? 0);
  const since = start === null ? null : Math.max(start, restartedAt);
  // `quiet` is always a problem rein is still retrying (one it stopped
  // retrying needs the person, and the bar says it with Retry now).
  const dueAt = since === null ? null : since + RECONNECT_TOAST_AFTER_MS;

  const [tick, setTick] = useState(0);
  const due = dueAt !== null && Date.now() >= dueAt;
  // `tick` re-arms a timer that fired a moment early.
  // biome-ignore lint/correctness/useExhaustiveDependencies: tick re-runs it on purpose
  useEffect(() => {
    if (dueAt === null || due) return;
    const wait = Math.max(0, dueAt - Date.now());
    const planned = Date.now() + wait;
    const timer = setTimeout(() => {
      // Far later than planned means the device slept: that is a resume.
      if (Date.now() - planned > LATE_TIMER_MS) restart();
      setTick((each) => each + 1);
    }, wait);
    return () => clearTimeout(timer);
  }, [dueAt, due, tick]);

  // Before that it is loading: a first connect with saved threads on screen,
  // or a link rein is bringing back. An outage whose toast the person closed
  // stays quiet.
  const cachedAt = useSavedAt();
  const savedAt = threadsOnScreen ? cachedAt : null;
  const online = useApp((state) => state.connection.status === "online");
  const downSince = useApp((state) => state.connection.downSince ?? null);
  const loading =
    !online &&
    !due &&
    (problem === null
      ? cachedAt !== null
      : isReconnecting(problem) && memory.closedFor !== `${computer}:${start}`);
  const loadingSince = useSince(loading, downSince);
  useLoadingToast(
    loadingSince === null ? null : Math.max(loadingSince, restartedAt),
    name,
    threadsOnScreen,
  );

  // What is on screen: the toast's id, the outage it is for, its words and
  // its action. New words update it in place; a different action (the
  // network came back, so Retry now helps) puts up a new toast instead, since
  // Sonner merges an update into the old toast's fields and would keep a
  // stale action.
  const shown = useRef<{ id: string; outage: string; words: string; action: string } | null>(null);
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
      if (quiet === null) memory.closedFor = null;
      return;
    }
    // The person closed it: it stays closed for the rest of this outage on
    // this computer, through Retries and resumes.
    const closedKey = `${computer}:${start}`;
    if (memory.closedFor === closedKey) return;
    const { title, description } = toastWords(quiet, name, t, savedAt);
    const action = problemAction(quiet);
    const label = action ? actionLabel(action, t) : null;
    const words = `${title}\u0000${description}`;
    const actionKey = label ?? "";
    const same = shown.current?.outage === outage && shown.current.action === actionKey;
    if (same && shown.current?.words === words) return;
    let id: string;
    if (same && shown.current) {
      id = shown.current.id;
    } else {
      takeDown();
      toastSeq += 1;
      id = `connection-reconnect:${toastSeq}`;
    }
    shown.current = { id, outage, words, action: actionKey };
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
        memory.closedFor = closedKey;
      },
      ...(action && label
        ? {
            action: {
              label,
              onClick: () => {
                restart();
                runConnectionAction(action);
              },
            },
          }
        : {}),
    });
  }, [quiet, due, since, start, computer, name, savedAt, t, takeDown]);

  // Leaving the phone layout takes it down (a closed one stays closed, in
  // `memory`); StrictMode's replay puts it back.
  useEffect(() => takeDown, [takeDown]);
  return null;
}
