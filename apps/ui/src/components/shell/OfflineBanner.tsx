import { ChevronDownIcon, HistoryIcon } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { problemAction, problemNeedsPerson } from "@/lib/client/connectionStatus";
import { useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import {
  actionLabel,
  ConnectionDetails,
  ConnectionIcon,
  runConnectionAction,
} from "./ConnectionDetails";
import { connectionHeadline, connectionSecondary, savedThreadsLine } from "./connectionCopy";
import { sidebarSpeaksFor, useConnectionProblem, useSavedAt } from "./useConnectionProblem";

/**
 * The desktop connection banner (ADR-092): what is wrong in one plain
 * sentence, the one action that helps, and a Details disclosure with the
 * steps and the facts to copy. Cached content stays on screen beneath it;
 * a blip that heals within a second never shows it.
 *
 * `beside` names where it sits: next to the thread list, a stopped
 * connection retrying could fix is the sidebar notice's to say; a blocked
 * reason is always said here (`sidebarSpeaksFor`).
 *
 * `needsPersonOnly` is the phone's: it shows only a problem the person must
 * fix, and the reconnect toast speaks for the rest (ADR-160).
 */
export function OfflineBanner({
  inline = false,
  beside = "surface",
  needsPersonOnly = false,
}: {
  inline?: boolean;
  beside?: "surface" | "threads";
  needsPersonOnly?: boolean;
}) {
  // On the phone the reconnect toast runs the hook's effects.
  const { problem, name } = useConnectionProblem({ effects: !needsPersonOnly });
  // Saved threads are worth a word only where threads are on screen, not
  // above Settings, Usage or Pull requests.
  const cachedAt = useSavedAt();
  const savedAt = beside === "threads" ? cachedAt : null;
  const lastSyncAt = useApp((state) => state.lastSyncAt);
  const status = useApp((state) => state.connection.status);
  const sidebarOpen = useApp((state) => state.ui.layout.sidebarOpen);
  const { t } = useTranslation("shell");
  const [open, setOpen] = useState(false);
  const detailsId = useId();

  if (beside === "threads" && sidebarOpen && sidebarSpeaksFor(problem, status)) return null;
  if (needsPersonOnly && !(problem && problemNeedsPerson(problem))) return null;
  if (!problem) {
    // Nothing wrong (yet), but the threads on screen are this device's saved
    // copy: say so, quietly, until a live daemon has reconciled them.
    if (savedAt === null || status === "online") return null;
    return (
      <div
        className={cn("q-banner", !inline && "q-banner-top")}
        style={inline ? { flex: "none", margin: "0 12px 8px" } : undefined}
        data-reason="saved"
      >
        <span className="ic">
          <HistoryIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
        <span className="grow" role="status">
          {savedThreadsLine(savedAt, t)}
        </span>
      </div>
    );
  }

  const secondary = connectionSecondary(problem, lastSyncAt, t, savedAt, beside === "threads");
  const action = problemAction(problem);
  const label = actionLabel(action, t);

  return (
    <div
      className={cn("q-banner wrap q-conn", !inline && "q-banner-top", open && "open")}
      style={inline ? { flex: "none", margin: "0 12px 8px" } : undefined}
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
      {open ? <ConnectionDetails id={detailsId} problem={problem} name={name} /> : null}
    </div>
  );
}
