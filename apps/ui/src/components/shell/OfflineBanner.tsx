import { ChevronDownIcon, XIcon } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { problemAction } from "@/lib/client/connectionStatus";
import { useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import {
  actionLabel,
  ConnectionDetails,
  ConnectionIcon,
  runConnectionAction,
} from "./ConnectionDetails";
import { connectionHeadline, connectionSecondary } from "./connectionCopy";
import {
  sidebarSpeaksFor,
  useConnectionProblem,
  useReconnectGrace,
  useSavedAt,
} from "./useConnectionProblem";

/**
 * The desktop connection notice (ADR-092): what is wrong in one plain
 * sentence, the one action that helps, and a Details disclosure with the
 * steps and the facts to copy. It floats under the header row with the other
 * notices (ADR-299), so a link that drops and returns never moves the screen.
 * An outage can last, and a card covers what is under it, so the person can
 * put it away; another problem, or the next outage, shows it again.
 *
 * It is for failures only. A connection still coming up, or one rein has been
 * bringing back for less than `RECONNECT_GRACE_MS`, is loading: the toast in
 * ReconnectToast.tsx says that.
 *
 * `beside` names where it sits: next to the thread list, a stopped
 * connection retrying could fix is the sidebar notice's to say; a blocked
 * reason is always said here (`sidebarSpeaksFor`).
 */
export function OfflineBanner({ beside = "surface" }: { beside?: "surface" | "threads" }) {
  const { problem, name } = useConnectionProblem();
  // Saved threads are worth a word only where threads are on screen, not
  // above Settings, Usage or Pull requests.
  const cachedAt = useSavedAt();
  const savedAt = beside === "threads" ? cachedAt : null;
  const lastSyncAt = useApp((state) => state.lastSyncAt);
  const status = useApp((state) => state.connection.status);
  const sidebarOpen = useApp((state) => state.ui.layout.sidebarOpen);
  const { t } = useTranslation("shell");
  const reconnecting = useReconnectGrace(problem);
  const [open, setOpen] = useState(false);
  /** The problem the person put away, until it is over or another takes its place. */
  const [hidden, setHidden] = useState<string | null>(null);
  const detailsId = useId();
  if (hidden !== null && problem?.reason !== hidden) setHidden(null);

  if (beside === "threads" && sidebarOpen && sidebarSpeaksFor(problem, status)) return null;
  if (!problem || reconnecting || problem.reason === hidden) return null;

  const secondary = connectionSecondary(problem, lastSyncAt, t, savedAt, beside === "threads");
  const action = problemAction(problem);
  const label = actionLabel(action, t);

  return (
    <div
      className={cn("q-banner wrap q-conn q-notice-card", open && "open")}
      data-reason={problem.reason}
    >
      <span className="ic">
        <ConnectionIcon problem={problem} />
      </span>
      <span className="grow" role="status">
        <b>{connectionHeadline(problem, name, t)}</b>
        {secondary.length > 0 ? (
          <span className="q-conn-sub">{` · ${secondary.join(" · ")}`}</span>
        ) : null}
      </span>
      <button
        type="button"
        className="q-btn ghost q-offline-action q-conn-more"
        aria-expanded={open}
        aria-controls={detailsId}
        onClick={() => setOpen((value) => !value)}
      >
        {t("connection.details")}
        <ChevronDownIcon
          className={cn("q-icon s12", open && "q-rot180")}
          strokeWidth={1.5}
          aria-hidden
        />
      </button>
      {action && label ? (
        <button
          type="button"
          className="q-btn ghost q-offline-action"
          onClick={() => runConnectionAction(action)}
        >
          {label}
        </button>
      ) : null}
      <Tip label={t("toasts.dismiss")}>
        <button
          type="button"
          className="q-ibtn q-notice-x"
          aria-label={t("toasts.dismiss")}
          onClick={() => {
            setOpen(false);
            setHidden(problem.reason);
          }}
        >
          <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      {open ? <ConnectionDetails id={detailsId} problem={problem} name={name} /> : null}
    </div>
  );
}
