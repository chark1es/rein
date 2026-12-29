import { useCallback, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useApp } from "@/lib/store/appStore";
import { dismissToast, progressToast } from "@/lib/toast";
import { savedThreadsLine } from "./connectionCopy";
import {
  useConnectionProblem,
  useDeadline,
  useReconnectGrace,
  useSavedAt,
  useSince,
} from "./useConnectionProblem";

/** How long connecting takes before a toast says so: most are over sooner. */
export const LOADING_TOAST_AFTER_MS = 3_000;

let toastSeq = 0;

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

  const shown = useRef<string | null>(null);
  const takeDown = useCallback(() => {
    const current = shown.current;
    shown.current = null;
    if (current) dismissToast(current);
  }, []);
  useEffect(() => {
    if (title === null) {
      takeDown();
      return;
    }
    // Keep the same id across page and language changes so a dismissed
    // notification stays dismissed through the current wait.
    shown.current ??= `connection-loading:${++toastSeq}`;
    progressToast(shown.current, {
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
