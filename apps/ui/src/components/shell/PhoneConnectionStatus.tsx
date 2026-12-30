import { CircleAlertIcon, LoaderCircleIcon, XIcon } from "lucide-react";
import { useId } from "react";
import { useTranslation } from "react-i18next";
import { Popover } from "@/components/common/Popover";
import {
  isReconnecting,
  RECONNECT_GRACE_MS,
  useConnectionProblem,
  useDeadline,
  useSavedAt,
  useSince,
} from "@/components/shell/useConnectionProblem";
import { problemAction } from "@/lib/client/connectionStatus";
import { clientFor, retryThreadList, useApp } from "@/lib/store/appStore";
import { machinePresence } from "@/lib/store/machines";
import {
  actionLabel,
  ConnectionDetails,
  ConnectionIcon,
  runConnectionAction,
} from "./ConnectionDetails";
import { connectionHeadline, connectionSecondary, savedThreadsLine } from "./connectionCopy";

/** Leave saved threads in place while the link comes up. Even a long retry
 * stays in the nav row, with the cause and recovery action a tap away. */
export function PhoneConnectionStatus({ threadsOnScreen }: { threadsOnScreen: boolean }) {
  const { t } = useTranslation("shell");
  const { problem, name: frontName, waiting } = useConnectionProblem();
  const status = useApp((state) => state.connection.status);
  const cachedAt = useSavedAt();
  const detailsId = useId();
  // The inbox also shows saved lists from other computers. Once the one
  // in front is ready, the indicator can name a link still catching up.
  const inbox = useApp((state) => threadsOnScreen && state.ui.route.kind === "inbox");
  const frontPending = useApp((state) => inbox && state.loadingThreads);
  const other = useApp((state) => {
    if (
      !inbox ||
      state.connection.status !== "online" ||
      state.savedData ||
      state.loadingThreads ||
      state.threadsError
    )
      return null;
    for (const [key, slice] of Object.entries(state.elsewhere)) {
      const presence = machinePresence(
        slice.connection.status,
        state.machines[key]?.alwaysOn ?? null,
        true,
      );
      if (
        presence === "connecting" ||
        (presence === "online" && (slice.savedData || slice.loadingThreads || slice.threadsError))
      )
        return key;
    }
    return null;
  });
  const target = useApp((state) => other ?? state.focus);
  const otherName = useApp((state) => (other ? state.machines[other]?.name : null));
  const saved = useApp((state) => (other ? state.elsewhere[other]?.savedData?.savedAt : null));
  const link = useApp((state) => (other ? state.elsewhere[other] : state)?.connection);
  const lastSyncAt = useApp(
    (state) => (other ? state.elsewhere[other] : state)?.lastSyncAt ?? null,
  );
  const failed = useApp((state) => {
    const slice = other ? state.elsewhere[other] : state;
    return (
      threadsOnScreen &&
      slice?.connection.status === "online" &&
      !slice.loadingThreads &&
      !!slice.threadsError
    );
  });
  const name = other ? (otherName ?? null) : frontName;
  const savedAt = threadsOnScreen ? (saved ?? cachedAt) : null;
  const backgroundSince = useSince(!!other && link?.status !== "online", link?.downSince ?? null);
  const slow = useDeadline(backgroundSince === null ? null : backgroundSince + RECONNECT_GRACE_MS);
  const again = link?.lastConnectedAt != null;
  const backgroundDue = useDeadline(
    backgroundSince !== null && again ? backgroundSince + 1000 : null,
  );
  if (status === "online" && savedAt === null && !other && !failed && !frontPending) return null;
  // Honour the connection diagnosis delay on short drops. A first handshake
  // and a saved list awaiting reconciliation are visible right away.
  if (savedAt === null && (other ? again && !backgroundDue && link?.status !== "online" : waiting))
    return null;

  const loading = !failed && !slow && (!problem || isReconnecting(problem));
  const key = again ? "reconnecting" : "connecting";
  const title = failed
    ? t("connection.refreshFailed") + (name ? ` · ${name}` : "")
    : slow
      ? name
        ? t("connection.headline.hostUnreachable", { name })
        : t("connection.headline.hostUnreachableUnnamed")
      : problem
        ? connectionHeadline(problem, name, t)
        : null;
  const label =
    !loading && title
      ? title
      : link?.status === "online"
        ? t("connection.refreshing") + (name ? ` · ${name}` : "")
        : name
          ? t(`connection.toast.${key}`, { name })
          : t(`connection.toast.${key}Unnamed`);
  const shownAt = savedAt ?? (slow ? lastSyncAt : null);
  const secondary = problem
    ? connectionSecondary(problem, lastSyncAt, t, savedAt, threadsOnScreen).join(" · ")
    : slow
      ? [t("connection.retrying"), shownAt !== null ? savedThreadsLine(shownAt, t) : null]
          .filter(Boolean)
          .join(" · ")
      : savedAt !== null
        ? savedThreadsLine(savedAt, t)
        : null;
  const action = failed || slow ? "retry" : problem && problemAction(problem);

  return (
    <Popover
      align="end"
      label={t("connection.detailsLabel")}
      triggerClassName="q-ph-connection"
      trigger={() => (
        <>
          {loading ? (
            <LoaderCircleIcon
              className="size-5 animate-spin text-muted-foreground motion-reduce:animate-none"
              aria-hidden
            />
          ) : problem ? (
            <ConnectionIcon problem={problem} />
          ) : (
            <CircleAlertIcon className="size-5 text-warning" aria-hidden />
          )}
          <span className="sr-only" aria-live="polite">
            {label}
          </span>
        </>
      )}
    >
      {({ close }) => (
        <>
          <div className="flex items-start gap-2">
            <div className="min-w-0 flex-1 wrap-anywhere">
              <strong>{title ?? label}</strong>
              {secondary ? <div className="mt-1 text-muted-foreground">{secondary}</div> : null}
            </div>
            <button
              type="button"
              className="-m-2 flex size-11 items-center justify-center"
              aria-label={t("toasts.dismiss")}
              onClick={close}
            >
              <XIcon className="size-4" aria-hidden />
            </button>
          </div>
          {action ? (
            <button
              type="button"
              className="q-btn secondary mt-3"
              onClick={() => {
                close();
                if (failed) void retryThreadList(target);
                else if (slow) clientFor(target)?.reconnectNow();
                else runConnectionAction(action);
              }}
            >
              {actionLabel(action, t)}
            </button>
          ) : null}
          {problem ? (
            <ConnectionDetails id={detailsId} problem={problem} name={name} className="q-ph-conn" />
          ) : null}
        </>
      )}
    </Popover>
  );
}
