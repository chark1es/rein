/**
 * The Servers list in a thread's Preview tab (ADR-158): every port the
 * thread's agent or terminals listen on, with Open, and Stop where the
 * computer allows it (ADR-203).
 */

import "./servers.css";

import { ExternalLinkIcon, SquareIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import type { LocalServer, LocalServersView } from "@/gen";
import { onServerLink, takeServerLink } from "@/lib/browserLinks";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { isPhoneApp } from "@/lib/platform/phoneStart";
import { getClient, openPreview } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { type BlockedReason, type OpenPlan, planFor, serverPreview } from "./openServer";
import { type ServersState, useThreadServers } from "./serversStore";

/** `localhost:5173`, the label a server goes by everywhere. */
export function serverLabel(port: number): string {
  return `localhost:${port}`;
}

function SourceLine({ server }: { server: LocalServer }) {
  const { t } = useTranslation("preview");
  const source =
    server.source.kind === "agent" ? t("servers.fromAgent") : t("servers.fromTerminal");
  return (
    <div className="q-srv-s">
      {server.process_name ? (
        <>
          <span className="q-mono">{server.process_name}</span>
          {" · "}
        </>
      ) : null}
      {source}
    </div>
  );
}

export const BLOCKED = {
  hosted: "servers.blocked.hosted",
  noShell: "servers.blocked.noShell",
  turnedOff: "servers.blocked.turnedOff",
  notPermitted: "servers.blocked.notPermitted",
  discoveryOff: "servers.blocked.discoveryOff",
  unsupportedOs: "servers.blocked.unsupportedOs",
} as const satisfies Record<BlockedReason, string>;

function ServerRow({
  threadId,
  server,
  plan,
  stoppable,
}: {
  threadId: string;
  server: LocalServer;
  plan: OpenPlan;
  stoppable: boolean;
}) {
  const { t } = useTranslation("preview");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const label = serverLabel(server.port);
  const blocked = plan.kind === "blocked";
  const phone = isPhoneApp();

  const open = async (
    where: "here" | "browser",
    link: { route: string; secure: boolean } = { route: "", secure: false },
  ) => {
    // Forwards carry plain HTTP: another computer's HTTPS page is never
    // quietly opened over HTTP.
    if (link.secure && plan.kind === "tunnel") {
      setError(t("servers.https", { port: server.port }));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const opened = await serverPreview(getClient(), threadId, server, plan, where);
      // On the same computer an HTTPS link opens over HTTPS.
      const preview =
        link.secure && plan.kind === "local"
          ? { ...opened, url: `https://localhost:${server.port}/` }
          : opened;
      if (where === "browser") await openExternalUrl(preview.url);
      else openPreview(label, threadId, link.route ? { ...preview, route: link.route } : preview);
    } catch (caught) {
      const words = errorWords(toProtoError(caught));
      setError(words.hint ? `${words.message} ${words.hint}` : words.message);
    } finally {
      setBusy(false);
    }
  };

  // The row leaves the list once the computer reports the server gone.
  const stop = async () => {
    setBusy(true);
    setError(null);
    try {
      await getClient().request({
        type: "local_servers",
        request: { type: "stop", thread_id: threadId, port: server.port },
      });
    } catch (caught) {
      const words = errorWords(toProtoError(caught));
      setError(words.hint ? `${words.message} ${words.hint}` : words.message);
    } finally {
      setBusy(false);
    }
  };

  // A `localhost` link clicked in the thread opens its server here, at the
  // link's own page, when it may open (ADR-148): on mount, and on every
  // click while the list is already showing.
  const openRef = useRef(open);
  openRef.current = open;
  useEffect(() => {
    if (blocked) return;
    const take = () => {
      const link = takeServerLink(threadId, server.port);
      if (link) void openRef.current("here", link);
    };
    take();
    return onServerLink(take);
  }, [blocked, threadId, server.port]);

  return (
    <li className="q-srv-row">
      <span className="q-srv-dot" aria-hidden />
      <div className="q-srv-main">
        <div className="q-srv-t q-mono" title={label}>
          {label}
        </div>
        <SourceLine server={server} />
        {error ? (
          <div className="q-srv-err" role="alert">
            {error}
          </div>
        ) : null}
      </div>
      {stoppable ? (
        <Tip label={t("servers.stop")}>
          <button
            type="button"
            className="q-ibtn q-srv-stop"
            aria-label={t("servers.stopLabel", { server: label })}
            disabled={busy}
            onClick={() => void stop()}
          >
            <SquareIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      ) : null}
      {!phone && plan.kind !== "demo" && !blocked ? (
        <Tip label={t("servers.openInBrowser")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("servers.openInBrowserLabel", { server: label })}
            disabled={busy}
            onClick={() => void open("browser")}
          >
            <ExternalLinkIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      ) : null}
      <button
        type="button"
        className="q-btn secondary q-srv-open"
        disabled={blocked || busy}
        aria-label={t("servers.openLabel", { server: label })}
        onClick={() => void open("here")}
      >
        {phone ? t("servers.openOnDevice") : t("servers.open")}
      </button>
    </li>
  );
}

/** The thread's servers, or why they cannot be listed or opened here. */
export function ServersList({ threadId, state }: { threadId: string; state: ServersState | null }) {
  const { t } = useTranslation("preview");
  if (!state) return null;
  const view: LocalServersView | null = state.view;
  const plan = view ? planFor(getClient(), view) : null;
  const count = view?.servers.length ?? 0;

  return (
    <section className="q-srv" aria-labelledby="q-srv-h">
      <div className="q-srv-head">
        <h2 id="q-srv-h">{t("servers.title")}</h2>
        {count > 0 ? <span className="q-srv-count">{formatNumber(count)}</span> : null}
      </div>
      {state.status === "loading" ? (
        <p className="q-srv-note">{t("servers.loading")}</p>
      ) : state.status === "unsupported" ? (
        <p className="q-srv-note">{t("servers.unsupported")}</p>
      ) : state.status === "error" ? (
        <p className="q-srv-note" role="alert">
          {state.error ? errorWords(state.error).message : t("servers.failed")}
        </p>
      ) : view && plan ? (
        <>
          {plan.kind === "blocked" && (count > 0 || plan.reason === "discoveryOff") ? (
            <p className={cn("q-srv-note", "q-srv-blocked")}>{t(BLOCKED[plan.reason])}</p>
          ) : null}
          {count === 0 ? (
            plan.kind === "blocked" && plan.reason === "discoveryOff" ? null : (
              <p className="q-srv-note">{t("servers.empty")}</p>
            )
          ) : (
            <ul className="q-srv-list">
              {view.servers.map((server) => (
                <ServerRow
                  key={server.port}
                  threadId={threadId}
                  server={server}
                  plan={plan}
                  stoppable={view.stoppable === true}
                />
              ))}
            </ul>
          )}
        </>
      ) : null}
    </section>
  );
}

/** The Servers list of `threadId`, watched while it shows. */
export function ServersSection({ threadId }: { threadId: string }) {
  const state = useThreadServers(threadId);
  return <ServersList threadId={threadId} state={state} />;
}
